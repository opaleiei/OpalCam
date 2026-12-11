use gif::{Encoder, Frame, Repeat};
use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

pub struct GifRecorder {
    encoder: Encoder<BufWriter<File>>,
    width: u16,
    height: u16,
    delay_cs: u16,
    rgba_scratch: Vec<u8>,
}

impl GifRecorder {
    pub fn create(
        path: &Path,
        width: u16,
        height: u16,
        fps: u32,
        loop_infinite: bool,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let file = BufWriter::new(File::create(path)?);
        let mut encoder = Encoder::new(file, width, height, &[])?;
        if loop_infinite {
            encoder.set_repeat(Repeat::Infinite)?;
        }
        let delay_cs = ((100.0 / (fps.max(1) as f32)).round() as u16).max(2);
        Ok(Self {
            encoder,
            width,
            height,
            delay_cs,
            rgba_scratch: vec![0u8; (width as usize) * (height as usize) * 4],
        })
    }

    pub fn write_bgra_frame(&mut self, bgra: &[u8]) -> Result<(), Box<dyn Error + Send + Sync>> {
        let expected = (self.width as usize) * (self.height as usize) * 4;
        if bgra.len() < expected {
            return Err("BGRA buffer too small for GIF frame".into());
        }
        for (dst, src) in self
            .rgba_scratch
            .chunks_exact_mut(4)
            .zip(bgra[..expected].chunks_exact(4))
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
        let mut frame = Frame::from_rgba_speed(self.width, self.height, &mut self.rgba_scratch, 10);
        frame.delay = self.delay_cs;
        self.encoder.write_frame(&frame)?;
        Ok(())
    }

    pub fn finalize(self) -> Result<(), Box<dyn Error + Send + Sync>> {
        drop(self.encoder);
        Ok(())
    }
}
