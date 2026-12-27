use super::BLOCK;
use std::collections::VecDeque;

/// Speech is this much louder than the noise of the room.
const ABOVE_FLOOR: f32 = 3.0;
/// The floor follows a louder room, doubling in about 12 seconds.
const RISE: f32 = 1.002;
/// Blocks kept after the last loud one, so that words are not cut off at the end.
const HOLD: usize = 12;
/// Blocks kept before a loud one, for soft first letters.
const LEAD: usize = 6;

/// Turns the noise between words into true silence. Without this, a microphone in a quiet room
/// would never pause, and Whisper would make up words for the noise.
pub struct Gate {
    silence_rms: f32,
    floor: f32,
    partial: Vec<f32>,
    /// Blocks that wait to see whether speech follows, and whether they are kept.
    waiting: VecDeque<(Vec<f32>, bool)>,
    hold: usize,
}

impl Gate {
    pub fn new(silence_rms: f32) -> Self {
        Self {
            silence_rms,
            floor: 0.002,
            partial: Vec::with_capacity(BLOCK),
            waiting: VecDeque::new(),
            hold: 0,
        }
    }

    /// Samples taken in but not given out yet.
    pub fn held(&self) -> usize {
        self.waiting.len() * BLOCK + self.partial.len()
    }

    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        for &sample in samples {
            self.partial.push(sample);
            if self.partial.len() == BLOCK {
                let block = std::mem::replace(&mut self.partial, Vec::with_capacity(BLOCK));
                self.push_block(block, out);
            }
        }
    }

    fn push_block(&mut self, block: Vec<f32>, out: &mut Vec<f32>) {
        let rms = (block.iter().map(|s| s * s).sum::<f32>() / BLOCK as f32).sqrt();
        let loud = rms > (self.floor * ABOVE_FLOOR).max(self.silence_rms);
        self.floor = (self.floor * RISE).min(rms.max(self.silence_rms / ABOVE_FLOOR));
        self.hold = if loud { HOLD } else { self.hold.saturating_sub(1) };
        if loud {
            self.waiting.iter_mut().for_each(|(_, keep)| *keep = true);
        }
        self.waiting.push_back((block, self.hold > 0));
        if self.waiting.len() > LEAD {
            self.release(out);
        }
    }

    fn release(&mut self, out: &mut Vec<f32>) {
        if let Some((block, keep)) = self.waiting.pop_front() {
            if keep {
                out.extend_from_slice(&block);
            } else {
                out.resize(out.len() + block.len(), 0.0);
            }
        }
    }

    pub fn flush(&mut self, out: &mut Vec<f32>) {
        while !self.waiting.is_empty() {
            self.release(out);
        }
        out.append(&mut self.partial);
    }
}
