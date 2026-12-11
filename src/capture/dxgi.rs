use crate::config::CaptureRect;
use std::error::Error;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTPUT_DESC, DXGI_OUTDUPL_FRAME_INFO,
};

pub struct DxgiCapturer {
    rect: CaptureRect,
    output_origin_x: i32,
    output_origin_y: i32,
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    cached_frame: Vec<u8>,
    has_first_frame: bool,
}

unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    pub fn new(rect: CaptureRect) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let rect = rect.clamped_even();
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut chosen_adapter: Option<IDXGIAdapter1> = None;
            let mut chosen_output1: Option<IDXGIOutput1> = None;
            let mut chosen_desc = DXGI_OUTPUT_DESC::default();

            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                let mut out_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(out_idx) {
                    let desc = output.GetDesc()?;
                    let dc = desc.DesktopCoordinates;
                    // Check if capture rect is completely inside this monitor output
                    if rect.x >= dc.left
                        && rect.y >= dc.top
                        && (rect.x + rect.width as i32) <= dc.right
                        && (rect.y + rect.height as i32) <= dc.bottom
                    {
                        chosen_adapter = Some(adapter.clone());
                        chosen_output1 = Some(output.cast()?);
                        chosen_desc = desc;
                        break;
                    }
                    out_idx += 1;
                }
                if chosen_output1.is_some() {
                    break;
                }
                adapter_idx += 1;
            }

            let adapter = chosen_adapter
                .ok_or("Capture region spans multiple monitors or falls outside desktop bounds")?;
            let output1 = chosen_output1.ok_or("No matching DXGI output")?;

            // When passing an explicit adapter to D3D11CreateDevice, DriverType must be D3D_DRIVER_TYPE_UNKNOWN,
            // OR pass None for adapter with D3D_DRIVER_TYPE_HARDWARE. Passing explicit adapter with UNKNOWN works on multi-GPU.
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            if D3D11CreateDevice(
                &adapter,
                windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .is_err()
            {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
            }

            let device = device.ok_or("D3D11CreateDevice returned None")?;
            let context = context.ok_or("D3D11DeviceContext returned None")?;

            let duplication = output1.DuplicateOutput(&device)?;

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: rect.width,
                Height: rect.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };

            let mut staging: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
            let staging = staging.ok_or("CreateTexture2D staging failed")?;

            let buf_len = (rect.width as usize) * (rect.height as usize) * 4;
            let mut cap = Self {
                rect,
                output_origin_x: chosen_desc.DesktopCoordinates.left,
                output_origin_y: chosen_desc.DesktopCoordinates.top,
                _device: device,
                context,
                duplication,
                staging,
                cached_frame: vec![0u8; buf_len],
                has_first_frame: false,
            };

            // Warm up with an initial GDI snapshot so even if desktop is completely static during first frames,
            // cached_frame already contains the true desktop contents!
            let mut gdi_init = super::gdi::GdiRegionCapturer::new(rect);
            if let Ok(slice) = gdi_init.capture_bgra() {
                cap.cached_frame.copy_from_slice(slice);
                cap.has_first_frame = true;
            }

            Ok(cap)
        }
    }

    pub fn rect(&self) -> CaptureRect {
        self.rect
    }

    pub fn capture_bgra(&mut self) -> Result<&[u8], Box<dyn Error + Send + Sync>> {
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let timeout_ms = if self.has_first_frame { 0 } else { 16 };
            let hr = self.duplication.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);

            if let Err(err) = hr {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(&self.cached_frame);
                }
                return Err(Box::new(err));
            }

            let result = (|| -> Result<(), Box<dyn Error + Send + Sync>> {
                let res = resource.ok_or("AcquireNextFrame resource is None")?;
                let tex: ID3D11Texture2D = res.cast()?;

                let rel_x = (self.rect.x - self.output_origin_x).max(0) as u32;
                let rel_y = (self.rect.y - self.output_origin_y).max(0) as u32;
                let src_box = D3D11_BOX {
                    left: rel_x,
                    top: rel_y,
                    front: 0,
                    right: rel_x + self.rect.width,
                    bottom: rel_y + self.rect.height,
                    back: 1,
                };

                self.context.CopySubresourceRegion(
                    &self.staging,
                    0,
                    0,
                    0,
                    0,
                    &tex,
                    0,
                    Some(&src_box),
                );

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

                let row_bytes = (self.rect.width as usize) * 4;
                let pitch = mapped.RowPitch as usize;
                let src_base = mapped.pData as *const u8;
                if pitch == row_bytes {
                    let src = std::slice::from_raw_parts(
                        src_base,
                        row_bytes * (self.rect.height as usize),
                    );
                    self.cached_frame.copy_from_slice(src);
                } else {
                    for y in 0..(self.rect.height as usize) {
                        let src_row = std::slice::from_raw_parts(src_base.add(y * pitch), row_bytes);
                        let dst_off = y * row_bytes;
                        self.cached_frame[dst_off..dst_off + row_bytes].copy_from_slice(src_row);
                    }
                }

                self.context.Unmap(&self.staging, 0);
                self.has_first_frame = true;
                Ok(())
            })();

            let _ = self.duplication.ReleaseFrame();
            result?;
            Ok(&self.cached_frame)
        }
    }
}
