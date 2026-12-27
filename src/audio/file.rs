//! Reads the sound of any audio or video file that Windows can play.

use anyhow::{Context, Result, ensure};
use std::path::Path;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::HSTRING;

const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

/// What the open and save dialogs offer.
pub const EXTENSIONS: &[&str] = &[
    "mp3", "m4a", "wav", "aac", "flac", "wma", "ogg", "opus", "mp4", "m4v", "mov", "mkv", "webm",
    "avi", "wmv", "3gp",
];

pub struct AudioFile {
    reader: IMFSourceReader,
    pub rate: usize,
    pub channels: usize,
    /// In seconds, or 0 if the file does not tell.
    pub length: f64,
    /// Read ahead by `open`, because the format is only certain once something was decoded.
    first: Option<Vec<f32>>,
}

impl AudioFile {
    pub fn open(path: &Path) -> Result<Self> {
        // Windows looks for a server when the path is not absolute.
        let full = std::path::absolute(path)?;
        full.metadata().with_context(|| format!("Cannot open {}", path.display()))?;
        wasapi::initialize_mta().ok()?;
        // SAFETY: plain COM calls. All pointers are to locals that outlive them. Media Foundation
        // counts its starts, and one that is left open only costs memory until the app ends.
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(full.as_os_str()), None)
                .context("Windows cannot play this kind of file")?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(AUDIO, true).context("There is no sound in this file")?;
            let format = MFCreateMediaType()?;
            format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            format.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
            reader
                .SetCurrentMediaType(AUDIO, None, &format)
                .context("Windows cannot play the sound of this file")?;
            let length = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|value| u64::try_from(&value).ok())
                .unwrap_or(0);
            let mut file =
                Self { reader, rate: 0, channels: 0, length: length as f64 / 1e7, first: None };
            // AAC of 24 kHz or less, as in voice memos, is first announced with twice the rate and
            // channels, and corrected with the first samples.
            while let Some(samples) = file.next()? {
                if !samples.is_empty() {
                    file.first = Some(samples);
                    break;
                }
            }
            (file.rate, file.channels) = file.format()?;
            Ok(file)
        }
    }

    fn format(&self) -> Result<(usize, usize)> {
        // SAFETY: plain COM calls.
        unsafe {
            let format = self.reader.GetCurrentMediaType(AUDIO)?;
            let rate = format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
            Ok((rate as usize, format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize))
        }
    }

    /// The next samples, channel after channel, or `None` at the end.
    pub fn read(&mut self) -> Result<Option<Vec<f32>>> {
        if let Some(first) = self.first.take() {
            return Ok(Some(first));
        }
        let samples = self.next()?;
        ensure!(self.format()? == (self.rate, self.channels), "The sound changes its format halfway");
        Ok(samples)
    }

    fn next(&mut self) -> Result<Option<Vec<f32>>> {
        let (mut flags, mut sample) = (0, None);
        // SAFETY: as above. The buffer stays locked, and so valid, while it is copied.
        unsafe {
            self.reader
                .ReadSample(AUDIO, 0, None, Some(&mut flags), None, Some(&mut sample))
                .context("This file is damaged")?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            let Some(sample) = sample else { return Ok(Some(Vec::new())) };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut length) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let bytes = std::slice::from_raw_parts(data, length as usize);
            let samples = bytes.as_chunks().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            buffer.Unlock()?;
            Ok(Some(samples))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_wav_and_refuses_what_is_no_sound() {
        let dir = std::env::temp_dir().join(format!("lecturenexus-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // One second of a stereo tone in 16 bits.
        let data: Vec<u8> = (0..8000 * 2).flat_map(|i| ((i % 40) as i16 * 100).to_le_bytes()).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        wav.extend(8000u32.to_le_bytes());
        wav.extend(32_000u32.to_le_bytes());
        wav.extend(b"\x04\0\x10\0data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(data);
        let good = dir.join("a tone.wav");
        std::fs::write(&good, wav).unwrap();
        let mut file = AudioFile::open(&good).unwrap();
        assert_eq!((file.rate, file.channels), (8000, 2));
        assert!((file.length - 1.0).abs() < 0.01, "{}", file.length);
        let mut samples = Vec::new();
        while let Some(more) = file.read().unwrap() {
            samples.extend(more);
        }
        assert_eq!(samples.len(), 16_000);
        assert!((samples[39] - 3900.0 / 32768.0).abs() < 0.001);
        drop(file);

        let low = dir.join("low rate.m4a");
        std::fs::write(&low, include_bytes!("low-rate.m4a")).unwrap();
        let mut file = AudioFile::open(&low).unwrap();
        let mut count = 0;
        while let Some(more) = file.read().unwrap() {
            count += more.len();
        }
        let seconds = count as f64 / (file.rate * file.channels) as f64;
        assert!((seconds - 1.0).abs() < 0.15, "{seconds} s at {} Hz", file.rate);
        drop(file);

        std::fs::write(dir.join("text.mp3"), "not music").unwrap();
        assert!(AudioFile::open(&dir.join("text.mp3")).is_err());
        assert!(AudioFile::open(&dir.join("missing.wav")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
