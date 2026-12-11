use crate::config::{AppConfig, WatermarkPos};
use std::ffi::c_void;
use std::time::Instant;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetObjectW, ReleaseDC,
    SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, ICONINFO, SM_CXCURSOR, SM_CYCURSOR,
};

struct ClickRipple {
    x: i32,
    y: i32,
    color: [u8; 3],
    started: Instant,
}

pub struct WatermarkImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct CursorDib {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    size: i32,
}

unsafe impl Send for CursorDib {}

impl CursorDib {
    fn new(size: i32) -> Option<Self> {
        unsafe {
            let screen_dc = GetDC(HWND::default());
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                ReleaseDC(HWND::default(), screen_dc);
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size,
                    biHeight: -size,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let old_obj = SelectObject(mem_dc, bitmap);
            ReleaseDC(HWND::default(), screen_dc);
            Some(Self {
                mem_dc,
                bitmap,
                old_obj,
                bits: bits as *mut u8,
                size,
            })
        }
    }
}

impl Drop for CursorDib {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

pub struct FrameCompositor {
    ripples: Vec<ClickRipple>,
    prev_lbutton: bool,
    prev_rbutton: bool,
    cursor_dib: Option<CursorDib>,
    watermark_img: Option<WatermarkImage>,
}

impl FrameCompositor {
    pub fn new(cfg: &AppConfig) -> Self {
        let watermark_img = cfg
            .watermark_image_path
            .as_ref()
            .and_then(|p| image::open(p).ok())
            .map(|img| {
                let rgba = img.to_rgba8();
                WatermarkImage {
                    width: rgba.width(),
                    height: rgba.height(),
                    rgba: rgba.into_raw(),
                }
            });

        Self {
            ripples: Vec::new(),
            prev_lbutton: false,
            prev_rbutton: false,
            cursor_dib: CursorDib::new(128),
            watermark_img,
        }
    }

    pub fn apply(
        &mut self,
        bgra: &mut [u8],
        width: u32,
        height: u32,
        origin_x: i32,
        origin_y: i32,
        cfg: &AppConfig,
        current_fps: f32,
    ) {
        let now = Instant::now();

        // Update mouse click edge detection
        if cfg.capture_cursor && cfg.click_effects {
            let l_down = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
            let r_down = unsafe { (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0 };
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            let has_cursor = unsafe { GetCursorInfo(&mut ci).is_ok() };
            if has_cursor {
                let rx = ci.ptScreenPos.x - origin_x;
                let ry = ci.ptScreenPos.y - origin_y;
                if l_down && !self.prev_lbutton {
                    self.ripples.push(ClickRipple {
                        x: rx,
                        y: ry,
                        color: cfg.left_click_color,
                        started: now,
                    });
                }
                if r_down && !self.prev_rbutton {
                    self.ripples.push(ClickRipple {
                        x: rx,
                        y: ry,
                        color: cfg.right_click_color,
                        started: now,
                    });
                }
            }
            self.prev_lbutton = l_down;
            self.prev_rbutton = r_down;
        }

        self.ripples
            .retain(|r| now.duration_since(r.started).as_secs_f32() < 0.38);

        if cfg.capture_cursor {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetCursorInfo(&mut ci).is_ok() } && (ci.flags.0 & CURSOR_SHOWING.0) != 0 {
                let cx = ci.ptScreenPos.x - origin_x;
                let cy = ci.ptScreenPos.y - origin_y;

                if cfg.cursor_highlight {
                    draw_filled_circle(
                        bgra,
                        width,
                        height,
                        cx,
                        cy,
                        cfg.cursor_highlight_radius as i32,
                        cfg.cursor_highlight_color,
                    );
                }

                for rip in &self.ripples {
                    let t = now.duration_since(rip.started).as_secs_f32() / 0.38;
                    let radius = 6.0 + t * 28.0;
                    let alpha = ((1.0 - t) * 210.0).clamp(0.0, 255.0) as u8;
                    draw_ring(
                        bgra,
                        width,
                        height,
                        rip.x,
                        rip.y,
                        radius,
                        3.0,
                        [rip.color[0], rip.color[1], rip.color[2], alpha],
                    );
                }

                // Composite real OS cursor icon
                self.draw_os_cursor(bgra, width, height, ci.hCursor, ci.ptScreenPos, origin_x, origin_y);
            }
        }

        // Optional watermark (disabled by default!)
        if cfg.watermark_enabled {
            if let Some(wm) = &self.watermark_img {
                blend_rgba_watermark(
                    bgra,
                    width,
                    height,
                    wm,
                    cfg.watermark_pos,
                    cfg.watermark_opacity,
                );
            } else if !cfg.watermark_text.trim().is_empty() {
                draw_bitmap_text_watermark(
                    bgra,
                    width,
                    height,
                    cfg.watermark_text.trim(),
                    cfg.watermark_pos,
                    cfg.watermark_opacity,
                );
            }
        }

        if cfg.show_fps_overlay {
            let label = format!("{:.0} FPS", current_fps.max(0.0));
            draw_fps_badge(bgra, width, height, &label);
        }
    }

    fn draw_os_cursor(
        &mut self,
        bgra: &mut [u8],
        width: u32,
        height: u32,
        hcursor: windows::Win32::UI::WindowsAndMessaging::HCURSOR,
        pt: POINT,
        origin_x: i32,
        origin_y: i32,
    ) {
        let Some(dib) = self.cursor_dib.as_mut() else {
            return;
        };
        unsafe {
            let mut icon_info = ICONINFO::default();
            if GetIconInfo(hcursor, &mut icon_info).is_err() {
                return;
            }
            let hot_x = icon_info.xHotspot as i32;
            let hot_y = icon_info.yHotspot as i32;

            // Determine native 1:1 cursor dimensions (do NOT stretch to scratch DIB size)
            let mut bm = BITMAP::default();
            let (native_w, native_h) = if !icon_info.hbmColor.is_invalid()
                && GetObjectW(
                    icon_info.hbmColor,
                    std::mem::size_of::<BITMAP>() as i32,
                    Some(&mut bm as *mut _ as *mut c_void),
                ) > 0
            {
                (bm.bmWidth, bm.bmHeight.abs())
            } else if !icon_info.hbmMask.is_invalid()
                && GetObjectW(
                    icon_info.hbmMask,
                    std::mem::size_of::<BITMAP>() as i32,
                    Some(&mut bm as *mut _ as *mut c_void),
                ) > 0
            {
                // Monochrome cursor mask stacks AND + XOR bitmaps vertically
                (bm.bmWidth, (bm.bmHeight.abs() / 2).max(1))
            } else {
                (GetSystemMetrics(SM_CXCURSOR), GetSystemMetrics(SM_CYCURSOR))
            };

            if !icon_info.hbmMask.is_invalid() {
                let _ = DeleteObject(icon_info.hbmMask);
            }
            if !icon_info.hbmColor.is_invalid() {
                let _ = DeleteObject(icon_info.hbmColor);
            }

            let cur_w = native_w.clamp(1, dib.size);
            let cur_h = native_h.clamp(1, dib.size);
            let cw = cur_w as usize;
            let ch = cur_h as usize;
            let stride_px = dib.size as usize;
            let slice = std::slice::from_raw_parts_mut(dib.bits, stride_px * stride_px * 4);
            for row in 0..ch {
                let row_off = row * stride_px * 4;
                slice[row_off..row_off + cw * 4].fill(0);
            }

            if DrawIconEx(
                dib.mem_dc,
                0,
                0,
                hcursor,
                cur_w,
                cur_h,
                0,
                None,
                DI_NORMAL,
            )
            .is_err()
            {
                return;
            }

            let dst_x0 = pt.x - origin_x - hot_x;
            let dst_y0 = pt.y - origin_y - hot_y;

            for sy in 0..(cur_h as usize) {
                let dy = dst_y0 + sy as i32;
                if dy < 0 || dy >= height as i32 {
                    continue;
                }
                for sx in 0..(cur_w as usize) {
                    let dx = dst_x0 + sx as i32;
                    if dx < 0 || dx >= width as i32 {
                        continue;
                    }
                    let si = (sy * stride_px + sx) * 4;
                    let b = slice[si];
                    let g = slice[si + 1];
                    let r = slice[si + 2];
                    let a = slice[si + 3];
                    if a == 0 {
                        // Some monochrome cursors draw opaque pixels with alpha==0
                        if b != 0 || g != 0 || r != 0 {
                            let di = ((dy as u32 * width + dx as u32) * 4) as usize;
                            bgra[di] = b;
                            bgra[di + 1] = g;
                            bgra[di + 2] = r;
                            bgra[di + 3] = 255;
                        }
                        continue;
                    }
                    let di = ((dy as u32 * width + dx as u32) * 4) as usize;
                    let alpha = a as u32;
                    let inv = 255 - alpha;
                    bgra[di] = ((b as u32 * alpha + bgra[di] as u32 * inv) / 255) as u8;
                    bgra[di + 1] = ((g as u32 * alpha + bgra[di + 1] as u32 * inv) / 255) as u8;
                    bgra[di + 2] = ((r as u32 * alpha + bgra[di + 2] as u32 * inv) / 255) as u8;
                    bgra[di + 3] = 255;
                }
            }
        }
    }
}

fn draw_filled_circle(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    cx: i32,
    cy: i32,
    radius: i32,
    rgba: [u8; 4],
) {
    if radius <= 0 || rgba[3] == 0 {
        return;
    }
    let min_x = (cx - radius - 1).max(0);
    let max_x = (cx + radius + 1).min(width as i32 - 1);
    let min_y = (cy - radius - 1).max(0);
    let max_y = (cy + radius + 1).min(height as i32 - 1);
    let r_f = radius as f32;
    let r_sq = r_f * r_f;
    let inner = (r_f - 1.0).max(0.0);
    let inner_sq = inner * inner;
    let full_a = rgba[3] as u32;

    for y in min_y..=max_y {
        let dy = (y - cy) as f32;
        let dy_sq = dy * dy;
        for x in min_x..=max_x {
            let dx = (x - cx) as f32;
            let d_sq = dx * dx + dy_sq;
            if d_sq <= r_sq {
                let a = if d_sq <= inner_sq {
                    full_a
                } else {
                    let edge = (r_f - d_sq.sqrt()).clamp(0.0, 1.0);
                    ((rgba[3] as f32) * edge) as u32
                };
                let inv = 255 - a;
                let idx = ((y as u32 * width + x as u32) * 4) as usize;
                bgra[idx] = ((rgba[2] as u32 * a + bgra[idx] as u32 * inv) / 255) as u8;
                bgra[idx + 1] = ((rgba[1] as u32 * a + bgra[idx + 1] as u32 * inv) / 255) as u8;
                bgra[idx + 2] = ((rgba[0] as u32 * a + bgra[idx + 2] as u32 * inv) / 255) as u8;
            }
        }
    }
}

fn draw_ring(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    cx: i32,
    cy: i32,
    radius: f32,
    thickness: f32,
    rgba: [u8; 4],
) {
    if rgba[3] == 0 {
        return;
    }
    let r_outer = (radius + thickness).ceil() as i32 + 1;
    let min_x = (cx - r_outer).max(0);
    let max_x = (cx + r_outer).min(width as i32 - 1);
    let min_y = (cy - r_outer).max(0);
    let max_y = (cy + r_outer).min(height as i32 - 1);

    for y in min_y..=max_y {
        let dy = (y - cy) as f32;
        for x in min_x..=max_x {
            let dx = (x - cx) as f32;
            let dist = (dx * dx + dy * dy).sqrt();
            let d_ring = (dist - radius).abs();
            if d_ring <= thickness {
                let edge = (1.0 - (d_ring / thickness)).clamp(0.0, 1.0);
                let a = ((rgba[3] as f32) * edge) as u32;
                let inv = 255 - a;
                let idx = ((y as u32 * width + x as u32) * 4) as usize;
                bgra[idx] = ((rgba[2] as u32 * a + bgra[idx] as u32 * inv) / 255) as u8;
                bgra[idx + 1] = ((rgba[1] as u32 * a + bgra[idx + 1] as u32 * inv) / 255) as u8;
                bgra[idx + 2] = ((rgba[0] as u32 * a + bgra[idx + 2] as u32 * inv) / 255) as u8;
            }
        }
    }
}

fn blend_rgba_watermark(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    wm: &WatermarkImage,
    pos: WatermarkPos,
    opacity: f32,
) {
    let margin = 16i32;
    let (ox, oy) = match pos {
        WatermarkPos::TopLeft => (margin, margin),
        WatermarkPos::TopRight => (width as i32 - wm.width as i32 - margin, margin),
        WatermarkPos::BottomLeft => (margin, height as i32 - wm.height as i32 - margin),
        WatermarkPos::BottomRight => (
            width as i32 - wm.width as i32 - margin,
            height as i32 - wm.height as i32 - margin,
        ),
        WatermarkPos::Center => (
            (width as i32 - wm.width as i32) / 2,
            (height as i32 - wm.height as i32) / 2,
        ),
    };
    let op = opacity.clamp(0.05, 1.0);
    for sy in 0..wm.height {
        let dy = oy + sy as i32;
        if dy < 0 || dy >= height as i32 {
            continue;
        }
        for sx in 0..wm.width {
            let dx = ox + sx as i32;
            if dx < 0 || dx >= width as i32 {
                continue;
            }
            let si = ((sy * wm.width + sx) * 4) as usize;
            let a = ((wm.rgba[si + 3] as f32) * op) as u32;
            if a == 0 {
                continue;
            }
            let inv = 255 - a;
            let di = ((dy as u32 * width + dx as u32) * 4) as usize;
            bgra[di] = ((wm.rgba[si + 2] as u32 * a + bgra[di] as u32 * inv) / 255) as u8;
            bgra[di + 1] = ((wm.rgba[si + 1] as u32 * a + bgra[di + 1] as u32 * inv) / 255) as u8;
            bgra[di + 2] = ((wm.rgba[si] as u32 * a + bgra[di + 2] as u32 * inv) / 255) as u8;
        }
    }
}

fn draw_bitmap_text_watermark(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    text: &str,
    pos: WatermarkPos,
    opacity: f32,
) {
    let scale = 2i32;
    let char_w = 6 * scale;
    let char_h = 7 * scale;
    let text_w = (text.chars().count() as i32) * char_w;
    let margin = 16i32;
    let (ox, oy) = match pos {
        WatermarkPos::TopLeft => (margin, margin),
        WatermarkPos::TopRight => (width as i32 - text_w - margin, margin),
        WatermarkPos::BottomLeft => (margin, height as i32 - char_h - margin),
        WatermarkPos::BottomRight => (width as i32 - text_w - margin, height as i32 - char_h - margin),
        WatermarkPos::Center => ((width as i32 - text_w) / 2, (height as i32 - char_h) / 2),
    };
    let a = (opacity.clamp(0.1, 1.0) * 235.0) as u8;
    draw_tiny_text(bgra, width, height, ox + 1, oy + 1, text, scale, [0, 0, 0, a]);
    draw_tiny_text(bgra, width, height, ox, oy, text, scale, [255, 255, 255, a]);
}

fn draw_fps_badge(bgra: &mut [u8], width: u32, height: u32, text: &str) {
    let scale = 2i32;
    let box_w = (text.chars().count() as i32) * 6 * scale + 12;
    let box_h = 7 * scale + 10;
    for y in 8..(8 + box_h).min(height as i32) {
        for x in 8..(8 + box_w).min(width as i32) {
            let idx = ((y as u32 * width + x as u32) * 4) as usize;
            bgra[idx] = (bgra[idx] as u32 / 3) as u8;
            bgra[idx + 1] = (bgra[idx + 1] as u32 / 3) as u8;
            bgra[idx + 2] = (bgra[idx + 2] as u32 / 3) as u8;
        }
    }
    draw_tiny_text(bgra, width, height, 14, 13, text, scale, [80, 255, 110, 255]);
}

fn draw_tiny_text(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    text: &str,
    scale: i32,
    rgba: [u8; 4],
) {
    let a = rgba[3] as u32;
    let inv = 255 - a;
    for (ci, ch) in text.chars().enumerate() {
        let glyph = glyph_5x7(ch);
        let gx = x0 + (ci as i32) * 6 * scale;
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = gx + col * scale + sx;
                            let py = y0 + (row as i32) * scale + sy;
                            if px >= 0 && px < width as i32 && py >= 0 && py < height as i32 {
                                let idx = ((py as u32 * width + px as u32) * 4) as usize;
                                bgra[idx] = ((rgba[2] as u32 * a + bgra[idx] as u32 * inv) / 255) as u8;
                                bgra[idx + 1] = ((rgba[1] as u32 * a + bgra[idx + 1] as u32 * inv) / 255) as u8;
                                bgra[idx + 2] = ((rgba[0] as u32 * a + bgra[idx + 2] as u32 * inv) / 255) as u8;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    }
}

/// Converts a top-down BGRA buffer (`width * height * 4`) to NV12 (`width * height * 3 / 2`).
/// Width and height MUST be even.
pub fn bgra_to_nv12(bgra: &[u8], width: usize, height: usize, nv12_out: &mut [u8]) {
    debug_assert_eq!(width % 2, 0);
    debug_assert_eq!(height % 2, 0);
    let y_len = width * height;
    let total_len = y_len + y_len / 2;
    debug_assert!(nv12_out.len() >= total_len);
    debug_assert!(bgra.len() >= y_len * 4);

    let (y_plane, uv_plane) = nv12_out[..total_len].split_at_mut(y_len);
    let stride = width * 4;

    for row_pair in 0..(height / 2) {
        let y0 = row_pair * 2;
        let bgra_row0 = &bgra[y0 * stride..(y0 + 1) * stride];
        let bgra_row1 = &bgra[(y0 + 1) * stride..(y0 + 2) * stride];
        let (y_out0, y_out1) = y_plane[y0 * width..(y0 + 2) * width].split_at_mut(width);
        let uv_out = &mut uv_plane[row_pair * width..(row_pair + 1) * width];

        for ((((p0, p1), yo0), yo1), uv) in bgra_row0
            .chunks_exact(8)
            .zip(bgra_row1.chunks_exact(8))
            .zip(y_out0.chunks_exact_mut(2))
            .zip(y_out1.chunks_exact_mut(2))
            .zip(uv_out.chunks_exact_mut(2))
        {
            let b00 = p0[0] as i32;
            let g00 = p0[1] as i32;
            let r00 = p0[2] as i32;
            let b01 = p0[4] as i32;
            let g01 = p0[5] as i32;
            let r01 = p0[6] as i32;

            let b10 = p1[0] as i32;
            let g10 = p1[1] as i32;
            let r10 = p1[2] as i32;
            let b11 = p1[4] as i32;
            let g11 = p1[5] as i32;
            let r11 = p1[6] as i32;

            yo0[0] = (((66 * r00 + 129 * g00 + 25 * b00 + 128) >> 8) + 16) as u8;
            yo0[1] = (((66 * r01 + 129 * g01 + 25 * b01 + 128) >> 8) + 16) as u8;
            yo1[0] = (((66 * r10 + 129 * g10 + 25 * b10 + 128) >> 8) + 16) as u8;
            yo1[1] = (((66 * r11 + 129 * g11 + 25 * b11 + 128) >> 8) + 16) as u8;

            let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
            let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

            uv[0] = (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128) as u8;
            uv[1] = (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_nv12_pure_white_and_black() {
        let w = 4usize;
        let h = 4usize;
        let mut nv12 = vec![0u8; w * h * 3 / 2];

        // Pure black BGRA (0, 0, 0, 255)
        let black = vec![0u8; w * h * 4];
        bgra_to_nv12(&black, w, h, &mut nv12);
        assert!(nv12[..w * h].iter().all(|&y| y == 16));
        assert!(nv12[w * h..].iter().all(|&uv| uv == 128));

        // Pure white BGRA (255, 255, 255, 255)
        let white = vec![255u8; w * h * 4];
        bgra_to_nv12(&white, w, h, &mut nv12);
        assert!(nv12[..w * h].iter().all(|&y| y == 235));
        assert!(nv12[w * h..].iter().all(|&uv| uv == 128));
    }

    #[test]
    fn bgra_to_nv12_gradient_exact_and_1080p_speed() {
        let w = 1920usize;
        let h = 1080usize;
        let mut bgra = vec![0u8; w * h * 4];
        for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
            px[0] = (i % 256) as u8;
            px[1] = ((i * 3) % 256) as u8;
            px[2] = ((i * 7) % 256) as u8;
            px[3] = 255;
        }
        let mut nv12 = vec![0u8; w * h * 3 / 2];
        let t0 = Instant::now();
        bgra_to_nv12(&bgra, w, h, &mut nv12);
        let dt = t0.elapsed();
        eprintln!("bgra_to_nv12 1080p took {dt:?}");

        // Spot-check first 2x2 block against BT.601 integer formula
        let b00 = bgra[0] as i32;
        let g00 = bgra[1] as i32;
        let r00 = bgra[2] as i32;
        let expected_y00 = (((66 * r00 + 129 * g00 + 25 * b00 + 128) >> 8) + 16) as u8;
        assert_eq!(nv12[0], expected_y00);

        let b01 = bgra[4] as i32;
        let g01 = bgra[5] as i32;
        let r01 = bgra[6] as i32;
        let b10 = bgra[w * 4] as i32;
        let g10 = bgra[w * 4 + 1] as i32;
        let r10 = bgra[w * 4 + 2] as i32;
        let b11 = bgra[w * 4 + 4] as i32;
        let g11 = bgra[w * 4 + 5] as i32;
        let r11 = bgra[w * 4 + 6] as i32;
        let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
        let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
        let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;
        let expected_u = (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128) as u8;
        let expected_v = (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128) as u8;
        assert_eq!(nv12[w * h], expected_u);
        assert_eq!(nv12[w * h + 1], expected_v);
    }
}
