use crate::capture::compositor::FrameCompositor;
use crate::capture::ActiveCapturer;
use crate::config::{AppConfig, CaptureMode, ImageFormat};
use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, ExtendedColorType, RgbaImage};
use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

pub fn capture_and_save_screenshot(
    cfg: &AppConfig,
    target_window: Option<(isize, u32, u32)>,
) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    let rect = cfg.capture_rect.clamped_even();
    let (mut capturer, width, height, ox, oy) = match cfg.mode {
        CaptureMode::WindowCapture => {
            if let Some((hwnd, w, h)) = target_window {
                let w = (w.max(160)) & !1;
                let h = (h.max(120)) & !1;
                (ActiveCapturer::new_window(hwnd, w, h), w, h, 0, 0)
            } else {
                (
                    ActiveCapturer::new_screen_region(rect),
                    rect.width,
                    rect.height,
                    rect.x,
                    rect.y,
                )
            }
        }
        CaptureMode::ScreenRegion | CaptureMode::AudioOnly => (
            ActiveCapturer::new_screen_region(rect),
            rect.width,
            rect.height,
            rect.x,
            rect.y,
        ),
    };

    let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
    capturer.capture_into(&mut bgra)?;
    let mut shot_cfg = cfg.clone();
    shot_cfg.capture_cursor = cfg.screenshot_include_cursor;
    let mut comp = FrameCompositor::new(&shot_cfg);
    comp.apply(&mut bgra, width, height, ox, oy, &shot_cfg, 0.0);
    save_bgra_screenshot(&bgra, width, height, &shot_cfg)
}

pub fn save_bgra_screenshot(
    bgra: &[u8],
    width: u32,
    height: u32,
    cfg: &AppConfig,
) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    cfg.ensure_output_dir()?;
    let expected = (width as usize) * (height as usize) * 4;
    if bgra.len() < expected {
        return Err("Screenshot buffer smaller than expected dimensions".into());
    }

    let mut rgba = vec![0u8; expected];
    for (dst, src) in rgba
        .chunks_exact_mut(4)
        .zip(bgra[..expected].chunks_exact(4))
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }

    let ext = match cfg.image_format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Bmp => "bmp",
    };
    let out_path = cfg.next_output_path(ext);

    match cfg.image_format {
        ImageFormat::Png => {
            let img = RgbaImage::from_raw(width, height, rgba)
                .ok_or("Failed to construct RgbaImage")?;
            img.save_with_format(&out_path, image::ImageFormat::Png)?;
        }
        ImageFormat::Jpeg => {
            let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
            for px in rgba.chunks_exact(4) {
                rgb.push(px[0]);
                rgb.push(px[1]);
                rgb.push(px[2]);
            }
            let file = BufWriter::new(File::create(&out_path)?);
            let mut enc = JpegEncoder::new_with_quality(file, cfg.jpeg_quality.clamp(50, 100));
            enc.encode(&rgb, width, height, ExtendedColorType::Rgb8)?;
        }
        ImageFormat::Bmp => {
            let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
            for px in rgba.chunks_exact(4) {
                rgb.push(px[0]);
                rgb.push(px[1]);
                rgb.push(px[2]);
            }
            image::save_buffer_with_format(
                &out_path,
                &rgb,
                width,
                height,
                ColorType::Rgb8,
                image::ImageFormat::Bmp,
            )?;
        }
    }

    Ok(out_path)
}
