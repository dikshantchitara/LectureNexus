use anyhow::Result;
use rubato::audioadapter_buffers::direct::SequentialSlice;
use rubato::{Fft, FixedSync, Resampler as _};

/// Streams interleaved audio at any rate into mono at another.
pub struct Resampler {
    channels: usize,
    /// `None` when the rates are the same.
    fft: Option<Fft<f32>>,
    pending: Vec<f32>,
    out: Vec<f32>,
}

impl Resampler {
    pub fn new(from: usize, to: usize, channels: usize) -> Result<Self> {
        let fft = (from != to)
            .then(|| Fft::new(from, to, 1024, 1, FixedSync::Input))
            .transpose()?;
        let out = vec![0.0; fft.as_ref().map_or(0, |f| f.output_frames_max())];
        Ok(Self { channels, fft, pending: Vec::new(), out })
    }

    pub fn push(&mut self, interleaved: impl Iterator<Item = f32>, sink: &mut Vec<f32>) -> Result<()> {
        let mut frame = (0.0, 0);
        for sample in interleaved {
            frame = (frame.0 + sample, frame.1 + 1);
            if frame.1 == self.channels {
                self.pending.push(frame.0 / self.channels as f32);
                frame = (0.0, 0);
            }
        }
        let Some(fft) = &mut self.fft else {
            sink.append(&mut self.pending);
            return Ok(());
        };
        let mut used = 0;
        while self.pending.len() - used >= fft.input_frames_next() {
            let need = fft.input_frames_next();
            let input = SequentialSlice::new(&self.pending[used..used + need], 1, need)?;
            let capacity = self.out.len();
            let mut output = SequentialSlice::new_mut(&mut self.out, 1, capacity)?;
            let (read, written) = fft.process_into_buffer(&input, &mut output, None)?;
            sink.extend_from_slice(&self.out[..written]);
            used += read;
        }
        self.pending.drain(..used);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::chunker::RATE;

    #[test]
    fn stereo_tone_keeps_its_length_pitch_and_level() {
        for rate in [48_000, 44_100, 16_000] {
            let mut r = Resampler::new(rate, RATE, 2).unwrap();
            let mut out = Vec::new();
            let tone = (0..rate * 2).flat_map(|i| {
                let s = (i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                [s, s]
            });
            // Odd-sized pushes, because WASAPI packets do not line up with FFT blocks.
            let samples: Vec<f32> = tone.collect();
            for packet in samples.chunks(882) {
                r.push(packet.iter().copied(), &mut out).unwrap();
            }
            assert!(out.len().abs_diff(2 * RATE) < 1024, "{rate}: {} samples", out.len());
            let mid = &out[RATE / 2..RATE * 3 / 2];
            let crossings = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            assert!(crossings.abs_diff(440) <= 1, "{rate}: {crossings} Hz");
            let peak = mid.iter().fold(0f32, |a, s| a.max(s.abs()));
            assert!((0.45..0.55).contains(&peak), "{rate}: peak {peak}");
        }
    }
}
