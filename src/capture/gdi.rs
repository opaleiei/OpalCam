use crate::config::CaptureRect;
use crate::state::{MonitorInfo, WindowInfo};
use std::error::Error;
use std::ffi::c_void;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFOEXW, SRCCOPY,
    SetStretchBltMode,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible,
};

const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut list: Vec<MonitorInfo> = Vec::new();
    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<MonitorInfo>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let raw_name = &info.szDevice;
            let len = raw_name.iter().position(|&c| c == 0).unwrap_or(raw_name.len());
            let name = String::from_utf16_lossy(&raw_name[..len]);
            let is_primary = (info.monitorInfo.dwFlags & 1) != 0;
            list.push(MonitorInfo {
                name,
                x: r.left,
                y: r.top,
                width: (r.right - r.left).max(0) as u32,
                height: (r.bottom - r.top).max(0) as u32,
                is_primary,
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_proc),
            LPARAM(&mut list as *mut Vec<MonitorInfo> as isize),
        );
    }
    list.sort_by_key(|m| (!m.is_primary, m.x, m.y));
    list
}

pub fn get_window_bounds(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut rect = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut _ as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
        {
            return Some(rect);
        }
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            return Some(rect);
        }
        None
    }
}

pub fn enumerate_capturable_windows(own_pid: u32) -> Vec<WindowInfo> {
    struct EnumCtx {
        own_pid: u32,
        list: Vec<WindowInfo>,
    }

    unsafe extern "system" fn enum_win_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == ctx.own_pid {
            return BOOL(1);
        }

        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }

        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..copied as usize]);
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed == "Program Manager" {
            return BOOL(1);
        }

        if let Some(rc) = get_window_bounds(hwnd) {
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w >= 80 && h >= 60 {
                ctx.list.push(WindowInfo {
                    hwnd: hwnd.0 as isize,
                    title: trimmed.to_string(),
                    x: rc.left,
                    y: rc.top,
                    width: w as u32,
                    height: h as u32,
                });
            }
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        own_pid,
        list: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_win_proc),
            LPARAM(&mut ctx as *mut EnumCtx as isize),
        );
    }
    ctx.list
}

struct DibSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
}

unsafe impl Send for DibSurface {}

impl DibSurface {
    fn new(width: u32, height: u32) -> Result<Self, Box<dyn Error + Send + Sync>> {
        unsafe {
            let screen_dc = GetDC(HWND::default());
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                ReleaseDC(HWND::default(), screen_dc);
                return Err("CreateCompatibleDC failed".into());
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // Top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)?;
            if bitmap.is_invalid() || bits_ptr.is_null() {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(HWND::default(), screen_dc);
                return Err("CreateDIBSection failed".into());
            }
            let old_obj = SelectObject(mem_dc, bitmap);
            ReleaseDC(HWND::default(), screen_dc);

            Ok(Self {
                mem_dc,
                bitmap,
                old_obj,
                bits: bits_ptr as *mut u8,
                width,
                height,
            })
        }
    }

    fn as_slice(&self) -> &[u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts(self.bits, len) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

pub struct GdiRegionCapturer {
    rect: CaptureRect,
    dib: DibSurface,
}

impl GdiRegionCapturer {
    pub fn new(rect: CaptureRect) -> Self {
        let rect = rect.clamped_even();
        let dib = DibSurface::new(rect.width, rect.height).expect("Failed to allocate GDI DIB");
        Self { rect, dib }
    }

    pub fn capture_bgra(&mut self) -> Result<&[u8], Box<dyn Error + Send + Sync>> {
        unsafe {
            let screen_dc = GetDC(HWND::default());
            let res = BitBlt(
                self.dib.mem_dc,
                0,
                0,
                self.rect.width as i32,
                self.rect.height as i32,
                screen_dc,
                self.rect.x,
                self.rect.y,
                SRCCOPY,
            );
            ReleaseDC(HWND::default(), screen_dc);
            res?;
            Ok(self.dib.as_slice())
        }
    }
}

pub struct GdiWindowCapturer {
    hwnd: HWND,
    out_w: u32,
    out_h: u32,
    out_dib: DibSurface,
    src_dib: Option<DibSurface>,
}

impl GdiWindowCapturer {
    pub fn new(hwnd_raw: isize, out_w: u32, out_h: u32) -> Self {
        let out_w = (out_w.max(160)) & !1;
        let out_h = (out_h.max(120)) & !1;
        let out_dib = DibSurface::new(out_w, out_h).expect("Failed to allocate output DIB");
        Self {
            hwnd: HWND(hwnd_raw as *mut c_void),
            out_w,
            out_h,
            out_dib,
            src_dib: None,
        }
    }

    pub fn capture_bgra(&mut self) -> Result<&[u8], Box<dyn Error + Send + Sync>> {
        unsafe {
            if !IsWindow(self.hwnd).as_bool() {
                // Keep last frame if target window closed
                return Ok(self.out_dib.as_slice());
            }
            if IsIconic(self.hwnd).as_bool() {
                return Ok(self.out_dib.as_slice());
            }

            let Some(rc) = get_window_bounds(self.hwnd) else {
                return Ok(self.out_dib.as_slice());
            };
            let src_w = (rc.right - rc.left).max(2) as u32;
            let src_h = (rc.bottom - rc.top).max(2) as u32;

            let need_realloc = match &self.src_dib {
                Some(d) => d.width != src_w || d.height != src_h,
                None => true,
            };
            if need_realloc {
                self.src_dib = Some(DibSurface::new(src_w, src_h)?);
            }

            let src_dib = self.src_dib.as_ref().unwrap();
            let mut ok = PrintWindow(self.hwnd, src_dib.mem_dc, PW_RENDERFULLCONTENT).as_bool();
            if !ok {
                ok = PrintWindow(self.hwnd, src_dib.mem_dc, PRINT_WINDOW_FLAGS(0)).as_bool();
            }
            if !ok {
                let screen_dc = GetDC(HWND::default());
                let blit = BitBlt(
                    src_dib.mem_dc,
                    0,
                    0,
                    src_w as i32,
                    src_h as i32,
                    screen_dc,
                    rc.left,
                    rc.top,
                    SRCCOPY,
                );
                ReleaseDC(HWND::default(), screen_dc);
                if blit.is_err() {
                    return Ok(self.out_dib.as_slice());
                }
            }

            if src_w == self.out_w && src_h == self.out_h {
                self.out_dib.as_mut_slice().copy_from_slice(src_dib.as_slice());
            } else {
                // Clear letterbox background to black
                self.out_dib.as_mut_slice().fill(0);

                // Fit proportionally inside out_w x out_h
                let scale = (self.out_w as f64 / src_w as f64)
                    .min(self.out_h as f64 / src_h as f64);
                let dst_w = ((src_w as f64 * scale).round() as i32).max(1);
                let dst_h = ((src_h as f64 * scale).round() as i32).max(1);
                let dst_x = ((self.out_w as i32 - dst_w) / 2).max(0);
                let dst_y = ((self.out_h as i32 - dst_h) / 2).max(0);

                let _ = SetStretchBltMode(self.out_dib.mem_dc, HALFTONE);
                let _ = StretchBlt(
                    self.out_dib.mem_dc,
                    dst_x,
                    dst_y,
                    dst_w,
                    dst_h,
                    src_dib.mem_dc,
                    0,
                    0,
                    src_w as i32,
                    src_h as i32,
                    SRCCOPY,
                );
            }

            Ok(self.out_dib.as_slice())
        }
    }
}
