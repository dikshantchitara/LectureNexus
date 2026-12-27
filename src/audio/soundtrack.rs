use super::resampler::Resampler;
use crate::film::SOUND_RATE;
use anyhow::Result;

/// The sound of a video: everything that is heard, in stereo and as it is, while the transcriber
/// gets a mono mix without the noise of the room.
pub struct Soundtrack {
    tracks: Vec<Track>,
    /// Frames given out so far.
    done: usize,
}

struct Track {
    channels: usize,
    sides: [Resampler; 2],
    /// Left and right, waiting for the other tracks to get as far.
    ready: [Vec<f32>; 2],
}

impl Soundtrack {
    pub fn new(sources: usize) -> Result<Self> {
        let side = || Resampler::new(SOUND_RATE, SOUND_RATE, 1);
        let track = |_| Ok(Track { channels: 2, sides: [side()?, side()?], ready: Default::default() });
        Ok(Self { tracks: (0..sources).map(track).collect::<Result<_>>()?, done: 0 })
    }

    pub fn set_format(&mut self, source: usize, rate: usize, channels: usize) -> Result<()> {
        let track = &mut self.tracks[source];
        track.channels = channels;
        for side in &mut track.sides {
            *side = Resampler::new(rate, SOUND_RATE, 1)?;
        }
        Ok(())
    }

    pub fn push(&mut self, source: usize, interleaved: &[f32]) -> Result<()> {
        let track = &mut self.tracks[source];
        for (n, (side, ready)) in track.sides.iter_mut().zip(&mut track.ready).enumerate() {
            let frames = interleaved.chunks_exact(track.channels).map(|frame| match frame {
                [one] => *one,
                // Front, front, centre, bass, back, back: voices in films are in the centre.
                [_, _, centre, _, back @ ..] if back.len() > 1 => frame[n] + 0.7 * (centre + back[n]),
                _ => frame[n],
            });
            side.push(frames, ready)?;
        }
        Ok(())
    }

    pub fn push_silence(&mut self, source: usize, seconds: f64) {
        for ready in &mut self.tracks[source].ready {
            ready.resize(ready.len() + (seconds * SOUND_RATE as f64) as usize, 0.0);
        }
    }

    /// The mix as far as all tracks have come, left and right in turn.
    pub fn take(&mut self) -> Vec<f32> {
        let count = self.tracks.iter().map(|t| t.ready[0].len().min(t.ready[1].len())).min().unwrap_or(0);
        let mut mixed = vec![0.0; count * 2];
        for track in &mut self.tracks {
            for (n, ready) in track.ready.iter_mut().enumerate() {
                for (i, sample) in ready.drain(..count).enumerate() {
                    mixed[i * 2 + n] += sample;
                }
            }
        }
        self.done += count;
        mixed
    }

    /// The rest, cut or filled to end at exactly this time. For pauses, where all tracks stop.
    pub fn finish_at(&mut self, seconds: f64) -> Vec<f32> {
        let rest = ((seconds * SOUND_RATE as f64) as usize).saturating_sub(self.done);
        self.tracks.iter_mut().flat_map(|t| &mut t.ready).for_each(|r| r.resize(rest, 0.0));
        self.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_mixed_in_step_and_stop_together() {
        let mut sound = Soundtrack::new(2).unwrap();
        sound.set_format(1, SOUND_RATE, 1).unwrap();
        sound.push(0, &[0.1, 0.2, 0.1, 0.2, 0.1, 0.2]).unwrap();
        assert!(sound.take().is_empty(), "the microphone has nothing yet");
        sound.push(1, &[0.5, 0.5]).unwrap();
        assert_eq!(sound.take(), [0.6, 0.7, 0.6, 0.7]);
        // One frame is left of the first, and the pause is at five frames.
        let rest = sound.finish_at(5.0 / SOUND_RATE as f64 + 1e-9);
        assert_eq!(rest, [0.1, 0.2, 0.0, 0.0, 0.0, 0.0]);
        // Surround sound keeps its sides apart.
        let mut sound = Soundtrack::new(1).unwrap();
        sound.set_format(0, SOUND_RATE, 6).unwrap();
        sound.push(0, &[0.1, 0.2, 0.1, 9.0, 0.1, 0.0]).unwrap();
        let mixed = sound.take();
        assert!((mixed[0] - 0.24).abs() < 1e-6 && (mixed[1] - 0.27).abs() < 1e-6, "{mixed:?}");
    }
}
