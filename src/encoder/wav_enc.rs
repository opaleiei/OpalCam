use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

pub struct WavWriter {
    writer: BufWriter<File>,
    data_bytes: u32,
}

impl WavWriter {
    pub fn create(
        path: &Path,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let mut writer = BufWriter::new(File::create(path)?);
        let bits_per_sample: u16 = 16;
        let block_align: u16 = channels * (bits_per_sample / 8);
        let byte_rate: u32 = sample_rate * (block_align as u32);

        writer.write_all(b"RIFF")?;
        writer.write_all(&0u32.to_le_bytes())?; // placeholder file_size - 8
        writer.write_all(b"WAVE")?;
        writer.write_all(b"fmt ")?;
        writer.write_all(&16u32.to_le_bytes())?; // PCM fmt chunk size
        writer.write_all(&1u16.to_le_bytes())?; // PCM format = 1
        writer.write_all(&channels.to_le_bytes())?;
        writer.write_all(&sample_rate.to_le_bytes())?;
        writer.write_all(&byte_rate.to_le_bytes())?;
        writer.write_all(&block_align.to_le_bytes())?;
        writer.write_all(&bits_per_sample.to_le_bytes())?;
        writer.write_all(b"data")?;
        writer.write_all(&0u32.to_le_bytes())?; // placeholder data size

        Ok(Self {
            writer,
            data_bytes: 0,
        })
    }

    pub fn write_samples(&mut self, samples: &[i16]) -> Result<(), Box<dyn Error + Send + Sync>> {
        let bytes = unsafe {
            std::slice::from_raw_parts(samples.as_ptr() as *const u8, samples.len() * 2)
        };
        self.writer.write_all(bytes)?;
        self.data_bytes = self.data_bytes.saturating_add(bytes.len() as u32);
        Ok(())
    }

    pub fn finalize(mut self) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.writer.flush()?;
        let file = self.writer.get_mut();
        let riff_size = 36u32.saturating_add(self.data_bytes);
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&riff_size.to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&self.data_bytes.to_le_bytes())?;
        file.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_writer_patches_riff_headers() {
        let dir = std::env::temp_dir();
        let path = dir.join("opalcam_test_wav_header.wav");
        {
            let mut w = WavWriter::create(&path, 48_000, 2).expect("create wav");
            w.write_samples(&[100i16, -100, 200, -200]).expect("write");
            w.finalize().expect("finalize");
        }
        let bytes = std::fs::read(&path).expect("read wav");
        let _ = std::fs::remove_file(&path);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 36 + 8);
        assert_eq!(u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]), 8);
    }
}
