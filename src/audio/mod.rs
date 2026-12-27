pub mod capture;
pub mod chunker;
mod resampler;

use anyhow::Result;
use chunker::{AudioChunk, Chunker};
use resampler::Resampler;

/// Everything between raw device samples and chunks that are ready for Whisper.
pub struct FrontEnd {
    chunker: Chunker,
    resampler: Resampler,
    mono: Vec<f32>,
}

impl FrontEnd {
    pub fn new(silence_rms: f32, rate: usize, channels: usize) -> Result<Self> {
        Ok(Self {
            chunker: Chunker::new(silence_rms),
            resampler: Resampler::new(rate, channels)?,
            mono: Vec::new(),
        })
    }

    /// Switches to a new source format without losing pending audio.
    pub fn set_format(&mut self, rate: usize, channels: usize) -> Result<()> {
        self.resampler = Resampler::new(rate, channels)?;
        Ok(())
    }

    pub fn push(
        &mut self,
        interleaved: impl Iterator<Item = f32>,
        out: &mut Vec<AudioChunk>,
    ) -> Result<()> {
        self.resampler.push(interleaved, &mut self.mono)?;
        self.chunker.push(&self.mono, out);
        self.mono.clear();
        Ok(())
    }

    pub fn push_silence(&mut self, seconds: f64, out: &mut Vec<AudioChunk>) {
        self.chunker.push_silence(seconds, out);
    }

    pub fn flush(&mut self, out: &mut Vec<AudioChunk>) {
        self.chunker.flush(out);
    }

    pub fn cut(&mut self, out: &mut Vec<AudioChunk>) {
        self.chunker.cut(out);
    }

    pub fn pending_start(&self) -> Option<f64> {
        self.chunker.pending_start()
    }

    pub fn take_meter(&mut self) -> Vec<f32> {
        self.chunker.take_meter()
    }

    pub fn position(&self) -> f64 {
        self.chunker.position()
    }
}
