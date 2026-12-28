//! Tells the voices in a recording apart. A small model turns a piece of speech into a print of the
//! voice, and prints that are alike belong to one person. It knows nobody's name.

use super::chunker::RATE;
use anyhow::{Context, Result};
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use std::sync::Arc;
use tract_onnx::prelude::*;

/// Prints this alike are the same person, and add to what is known of the voice.
const SAME: f32 = 0.6;
/// Below this it is somebody new. In between, the nearest voice is the best guess. One person who is
/// taken for two can be put right by giving both the same name, but two who are taken for one cannot.
const NEW: f32 = 0.5;
/// Below this, even a few words show that it is somebody new.
const OTHER: f32 = 0.3;
/// Shorter speech has no print.
const SHORT: usize = RATE * 6 / 10;
/// From here on a print is clear enough for `OTHER`, and from there on for `NEW`.
const FEW: usize = RATE;
const ENOUGH: usize = RATE * 16 / 10;
/// More does not make the print better, only slower.
const LONGEST: usize = RATE * 8;

const BINS: usize = 80;
const FRAME: usize = RATE * 25 / 1000;
const STEP: usize = RATE / 100;
const FFT: usize = 512;

pub struct Voices {
    model: Arc<TypedRunnableModel>,
    fft: Arc<dyn Fft<f32>>,
    /// For every voice, the sum of its prints. Its direction is what counts.
    known: Vec<Vec<f32>>,
    last: Option<usize>,
}

impl Voices {
    pub fn load(mut model: &[u8]) -> Result<Self> {
        let model = tract_onnx::onnx()
            .model_for_read(&mut model)
            .and_then(|m| m.into_optimized())
            .and_then(|m| m.into_runnable())
            .context("Cannot load the voice model")?;
        Ok(Self { model, fft: FftPlanner::new().plan_fft_forward(FFT), known: Vec::new(), last: None })
    }

    /// Forgets everyone, for a new recording.
    pub fn forget(&mut self) {
        self.known.clear();
        self.last = None;
    }

    /// Which voice this is, counted from 0 in the order they were first heard. Speech that is too
    /// short to tell is taken for the last voice.
    pub fn who(&mut self, speech: &[f32]) -> Result<Option<usize>> {
        if speech.len() < SHORT {
            return Ok(self.last);
        }
        let skip = speech.len().saturating_sub(LONGEST) / 2;
        let print = self.print(&speech[skip..(skip + LONGEST).min(speech.len())])?;
        let likeness = self.known.iter().map(|k| likeness(k, &print)).enumerate();
        let (best, alike) = likeness.max_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((0, -1.0));
        let limit = match speech.len() {
            ENOUGH.. => NEW,
            FEW.. => OTHER,
            _ => -1.0,
        };
        // Long speech tells more about a voice than a few words.
        let weight = speech.len() as f32 / RATE as f32;
        if alike < limit {
            self.last = Some(self.known.len());
            self.known.push(print.iter().map(|p| p * weight).collect());
        } else if alike >= NEW {
            self.last = Some(best);
            if alike >= SAME {
                self.known[best].iter_mut().zip(&print).for_each(|(k, p)| *k += p * weight);
            }
        }
        Ok(self.last)
    }

    /// What is typical of the voice, as a direction of length 1.
    fn print(&self, speech: &[f32]) -> Result<Vec<f32>> {
        let frames = self.spectrum(speech);
        let input = tract_ndarray::Array3::from_shape_fn((1, frames.len(), BINS), |(_, f, b)| frames[f][b]);
        let output = self.model.run(tvec!(input.into_tensor().into()))?;
        let mut print: Vec<f32> = output[0].to_plain_array_view::<f32>()?.iter().copied().collect();
        let length = print.iter().map(|x| x * x).sum::<f32>().sqrt().max(f32::EPSILON);
        print.iter_mut().for_each(|x| *x /= length);
        Ok(print)
    }

    /// The loudness of 80 pitch ranges, every 10 ms, in the way the model was trained with: that of
    /// Kaldi, with the average of each range taken away.
    fn spectrum(&self, speech: &[f32]) -> Vec<[f32; BINS]> {
        let mel = |hz: f32| 1127.0 * (1.0 + hz / 700.0).ln();
        let low = mel(20.0);
        let width = (mel(RATE as f32 / 2.0) - low) / (BINS + 1) as f32;
        let turn = std::f32::consts::TAU / (FRAME - 1) as f32;
        let window: Vec<f32> = (0..FRAME).map(|i| (0.5 - 0.5 * (turn * i as f32).cos()).powf(0.85)).collect();
        let mut frames = Vec::new();
        for frame in speech.windows(FRAME).step_by(STEP) {
            let mean = frame.iter().sum::<f32>() / FRAME as f32;
            let mut wave = vec![Complex::default(); FFT];
            for i in 0..FRAME {
                let before = frame[i.saturating_sub(1)] - mean;
                wave[i].re = (frame[i] - mean - 0.97 * before) * window[i];
            }
            self.fft.process(&mut wave);
            let mut ranges = [0.0_f32; BINS];
            for (n, wave) in wave[..FFT / 2].iter().enumerate() {
                // Each range is a triangle that reaches to the middle of its neighbours.
                let at = (mel(n as f32 * RATE as f32 / FFT as f32) - low) / width;
                if at <= 0.0 {
                    continue;
                }
                let (left, part) = (at as usize, at.fract());
                if (1..=BINS).contains(&left) {
                    ranges[left - 1] += (1.0 - part) * wave.norm_sqr();
                }
                if left < BINS {
                    ranges[left] += part * wave.norm_sqr();
                }
            }
            frames.push(ranges.map(|x| x.max(f32::EPSILON).ln()));
        }
        for b in 0..BINS {
            let mean = frames.iter().map(|f| f[b]).sum::<f32>() / frames.len().max(1) as f32;
            frames.iter_mut().for_each(|f| f[b] -= mean);
        }
        frames
    }
}

/// From -1 to 1. `print` has the length 1.
fn likeness(known: &[f32], print: &[f32]) -> f32 {
    let length = known.iter().map(|x| x * x).sum::<f32>().sqrt().max(f32::EPSILON);
    known.iter().zip(print).map(|(k, p)| k * p).sum::<f32>() / length
}
