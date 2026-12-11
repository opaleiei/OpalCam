pub mod compositor;
pub mod dxgi;
pub mod gdi;

use crate::config::CaptureRect;
use std::error::Error;

pub enum ActiveCapturer {
    Dxgi(dxgi::DxgiCapturer),
    GdiRegion(gdi::GdiRegionCapturer),
    GdiWindow(gdi::GdiWindowCapturer),
}

impl ActiveCapturer {
    pub fn new_screen_region(rect: CaptureRect) -> Self {
        match dxgi::DxgiCapturer::new(rect) {
            Ok(cap) => ActiveCapturer::Dxgi(cap),
            Err(_) => ActiveCapturer::GdiRegion(gdi::GdiRegionCapturer::new(rect)),
        }
    }

    pub fn new_window(hwnd: isize, out_w: u32, out_h: u32) -> Self {
        ActiveCapturer::GdiWindow(gdi::GdiWindowCapturer::new(hwnd, out_w, out_h))
    }

    pub fn capture_into(&mut self, out_bgra: &mut Vec<u8>) -> Result<(), Box<dyn Error + Send + Sync>> {
        match self {
            ActiveCapturer::Dxgi(dx) => match dx.capture_bgra() {
                Ok(slice) => {
                    out_bgra.clear();
                    out_bgra.extend_from_slice(slice);
                    Ok(())
                }
                Err(_) => {
                    // Seamless fallback to GDI BitBlt if DXGI fails mid-session (e.g. UAC / display mode change)
                    let rect = dx.rect();
                    let mut gdi_cap = gdi::GdiRegionCapturer::new(rect);
                    let slice = gdi_cap.capture_bgra()?;
                    out_bgra.clear();
                    out_bgra.extend_from_slice(slice);
                    *self = ActiveCapturer::GdiRegion(gdi_cap);
                    Ok(())
                }
            },
            ActiveCapturer::GdiRegion(g) => {
                let slice = g.capture_bgra()?;
                out_bgra.clear();
                out_bgra.extend_from_slice(slice);
                Ok(())
            }
            ActiveCapturer::GdiWindow(w) => {
                let slice = w.capture_bgra()?;
                out_bgra.clear();
                out_bgra.extend_from_slice(slice);
                Ok(())
            }
        }
    }
}
