pub mod capture;
pub mod chunker;
pub mod file;
mod gate;
mod resampler;

use anyhow::Result;
use chunker::{AudioChunk, Chunker, RATE};
use gate::Gate;
use resampler::Resampler;

/// How finely the loudness of each source is remembered.
const BLOCK: usize = RATE * 30 / 1000;

/// Everything between raw device samples and chunks that are ready for Whisper. Several sources,
/// such as the PC and a microphone, are mixed into one.
pub struct FrontEnd {
    chunker: Chunker,
    tracks: Vec<Track>,
    /// Energy of the first two sources in each block since the start. Empty with one source.
    energy: Vec<[f32; 2]>,
}

struct Track {
    resampler: Resampler,
    /// For microphones, which are never fully silent.
    gate: Option<Gate>,
    raw: Vec<f32>,
    /// Waits for the other sources to get as far.
    ready: Vec<f32>,
}

/// The format of a source. The device replaces the numbers when its stream opens.
#[derive(Clone, Copy)]
pub struct Input {
    pub rate: usize,
    pub channels: usize,
    pub microphone: bool,
}

impl FrontEnd {
    pub fn new(silence_rms: f32, inputs: &[Input]) -> Result<Self> {
        let track = |i: &Input| {
            Ok(Track {
                resampler: Resampler::new(i.rate, i.channels)?,
                gate: i.microphone.then(|| Gate::new(silence_rms)),
                raw: Vec::new(),
                ready: Vec::new(),
            })
        };
        Ok(Self {
            chunker: Chunker::new(silence_rms),
            tracks: inputs.iter().map(track).collect::<Result<_>>()?,
            energy: Vec::new(),
        })
    }

    /// Switches a source to a new format without losing pending audio.
    pub fn set_format(&mut self, source: usize, rate: usize, channels: usize) -> Result<()> {
        self.tracks[source].resampler = Resampler::new(rate, channels)?;
        Ok(())
    }

    pub fn push(
        &mut self,
        source: usize,
        interleaved: impl Iterator<Item = f32>,
        out: &mut Vec<AudioChunk>,
    ) -> Result<()> {
        let track = &mut self.tracks[source];
        track.resampler.push(interleaved, &mut track.raw)?;
        match &mut track.gate {
            Some(gate) => gate.push(&track.raw, &mut track.ready),
            None => track.ready.extend_from_slice(&track.raw),
        }
        track.raw.clear();
        self.mix(out);
        Ok(())
    }

    pub fn push_silence(&mut self, source: usize, seconds: f64, out: &mut Vec<AudioChunk>) {
        let track = &mut self.tracks[source];
        if let Some(gate) = &mut track.gate {
            gate.flush(&mut track.ready);
        }
        track.ready.resize(track.ready.len() + (seconds * RATE as f64) as usize, 0.0);
        self.mix(out);
    }

    /// Passes on as much as all sources have.
    fn mix(&mut self, out: &mut Vec<AudioChunk>) {
        let from = out.len();
        let count = self.tracks.iter().map(|t| t.ready.len()).min().unwrap_or(0);
        if let [only] = &mut self.tracks[..] {
            self.chunker.push(&only.ready, out);
            only.ready.clear();
            return;
        }
        let at = self.chunker.samples();
        self.energy.resize((at + count).div_ceil(BLOCK), [0.0; 2]);
        let mut mixed = vec![0.0; count];
        for (n, track) in self.tracks.iter_mut().enumerate() {
            for (i, sample) in track.ready.drain(..count).enumerate() {
                mixed[i] += sample;
                self.energy[(at + i) / BLOCK][n] += sample * sample;
            }
        }
        mixed.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        self.chunker.push(&mixed, out);
        self.label(&mut out[from..]);
    }

    /// Notes who is heard in each chunk.
    fn label(&self, chunks: &mut [AudioChunk]) {
        for chunk in chunks {
            let from = (chunk.start * RATE as f64) as usize / BLOCK;
            let to = (from + chunk.samples.len().div_ceil(BLOCK)).min(self.energy.len());
            chunk.energy = self.energy.get(from..to).unwrap_or_default().to_vec();
        }
    }

    /// Sends everything pending. For the end of a recording, or of a part of it.
    pub fn flush(&mut self, out: &mut Vec<AudioChunk>) {
        // Whatever one source is ahead of the others is still worth hearing.
        for track in &mut self.tracks {
            if let Some(gate) = &mut track.gate {
                gate.flush(&mut track.ready);
            }
        }
        let longest = self.tracks.iter().map(|t| t.ready.len()).max().unwrap_or(0);
        self.tracks.iter_mut().for_each(|t| t.ready.resize(longest, 0.0));
        self.mix(out);
        let from = out.len();
        self.chunker.flush(out);
        self.label(&mut out[from..]);
    }

    pub fn cut(&mut self, out: &mut Vec<AudioChunk>) {
        let from = out.len();
        self.chunker.cut(out);
        self.label(&mut out[from..]);
    }

    pub fn pending_start(&self) -> Option<f64> {
        self.chunker.pending_start()
    }

    pub fn take_meter(&mut self) -> Vec<f32> {
        self.chunker.take_meter()
    }

    pub fn position(&self) -> f64 {
        self.chunker.samples() as f64 / RATE as f64
    }

    /// How far a source has come, which can be ahead of the others.
    pub fn position_of(&self, source: usize) -> f64 {
        let track = &self.tracks[source];
        let held = track.gate.as_ref().map_or(0, Gate::held);
        self.position() + (track.ready.len() + held) as f64 / RATE as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f64, loud: f32) -> Vec<f32> {
        let n = (seconds * RATE as f64) as usize;
        (0..n).map(|i| (i as f32 * 0.2).sin() * loud).collect()
    }

    fn input(microphone: bool) -> Input {
        Input { rate: RATE, channels: 1, microphone }
    }

    #[test]
    fn two_sources_stay_together_and_are_told_apart() {
        let mut front = FrontEnd::new(0.0005, &[input(false), input(true)]).unwrap();
        let mut out = Vec::new();
        // Others speak for 6 s, then I do. The microphone hums all the time.
        for second in 0..12 {
            let others = tone(1.0, if second < 6 { 0.2 } else { 0.0 });
            let me = tone(1.0, if second < 6 { 0.001 } else { 0.2 });
            for (a, b) in others.chunks(700).zip(me.chunks(700)) {
                front.push(1, b.iter().copied(), &mut out).unwrap();
                front.push(0, a.iter().copied(), &mut out).unwrap();
            }
        }
        front.flush(&mut out);
        let length: f64 = out.last().unwrap().end();
        assert!((11.9..12.2).contains(&length), "{length}");
        let who = |from, to| out[0].speaker(from, to);
        assert_eq!(who(1.0, 5.0), Some("Others"));
        assert_eq!(who(7.0, 11.0), Some("Me"));
        assert!((front.position_of(0) - front.position_of(1)).abs() < 0.01);
    }

    #[test]
    fn a_source_without_sound_does_not_hold_up_the_other() {
        let mut front = FrontEnd::new(0.0005, &[input(false), input(true)]).unwrap();
        let mut out = Vec::new();
        front.push(1, tone(5.0, 0.2).into_iter(), &mut out).unwrap();
        assert_eq!(front.position(), 0.0);
        front.push_silence(0, 5.0, &mut out);
        assert!(front.position() > 4.7);
        front.flush(&mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn a_humming_microphone_alone_gives_nothing_to_transcribe() {
        let mut front = FrontEnd::new(0.0005, &[input(true)]).unwrap();
        let mut out = Vec::new();
        front.push(0, tone(40.0, 0.003).into_iter(), &mut out).unwrap();
        front.flush(&mut out);
        assert!(out.is_empty(), "{}", out.len());
        front.push(0, tone(3.0, 0.1).into_iter(), &mut out).unwrap();
        front.flush(&mut out);
        assert_eq!(out.len(), 1);
        assert!((out[0].start - 40.0).abs() < 0.2, "{}", out[0].start);
    }
}
