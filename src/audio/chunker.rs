//! Energy-based silence gate that cuts 16 kHz mono audio into chunks Whisper can handle.

pub const RATE: usize = 16_000;
const FRAME: usize = RATE * 30 / 1000;
const MIN_CHUNK: usize = 15 * RATE;
const MAX_CHUNK: usize = 25 * RATE;
/// When no pause turns up, cut at the quietest frame in this last stretch of the chunk.
const CUT_WINDOW: usize = 3 * RATE;
/// Audio repeated at the start of the next chunk after a forced cut.
const OVERLAP: usize = RATE;
const PAUSE_FRAMES: usize = 700 / 30 + 1;
/// Dead silence this long means playback stopped, so the pending audio is sent right away.
const STOPPED_FRAMES: usize = 2000 / 30;
/// Less sound than this is a click or a notification, not speech.
const MIN_LOUD_FRAMES: usize = 300 / 30;

#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    /// Seconds since the session started.
    pub start: f64,
    pub samples: Vec<f32>,
    /// The first second repeats the end of the previous chunk.
    pub overlaps_previous: bool,
    /// With two sources, how loud each is: a pair for every 30 ms.
    pub energy: Vec<[f32; 2]>,
}

impl AudioChunk {
    /// Who is heard between two times in this chunk, when a microphone is recorded beside the PC.
    /// The voices of others can come back through the microphone, but not louder than at the PC.
    pub fn speaker(&self, from: f64, to: f64) -> Option<&'static str> {
        let at = |t: f64| ((t.max(0.0) / 0.03) as usize).min(self.energy.len());
        let sum = |n: usize| self.energy[at(from)..at(to)].iter().map(|e| e[n]).sum::<f32>();
        let (others, me) = (sum(0), sum(1));
        (others + me > 0.0).then_some(if me > others { "Me" } else { "Others" })
    }

    /// The samples between two times in this chunk.
    pub fn part(&self, from: f64, to: f64) -> &[f32] {
        let at = |t: f64| ((t.max(0.0) * RATE as f64) as usize).min(self.samples.len());
        &self.samples[at(from).min(at(to))..at(to)]
    }

    pub fn end(&self) -> f64 {
        self.start + self.samples.len() as f64 / RATE as f64
    }
}

pub struct Chunker {
    silence_rms: f32,
    /// Samples that do not fill a frame yet.
    partial: Vec<f32>,
    buf: Vec<f32>,
    /// RMS of each frame in `buf`.
    levels: Vec<f32>,
    /// Session position of the next frame, in samples.
    pos: usize,
    /// Recent loudness, so that pauses are found at any playback volume.
    loudness: f32,
    pause_run: usize,
    dead_run: usize,
    overlapped: bool,
    meter: Vec<f32>,
}

impl Chunker {
    pub fn new(silence_rms: f32) -> Self {
        Self {
            silence_rms,
            partial: Vec::with_capacity(FRAME),
            buf: Vec::with_capacity(MAX_CHUNK + FRAME),
            levels: Vec::new(),
            pos: 0,
            loudness: 0.0,
            pause_run: 0,
            dead_run: 0,
            overlapped: false,
            meter: Vec::new(),
        }
    }

    /// How much came in so far, in samples.
    pub fn samples(&self) -> usize {
        self.pos + self.partial.len()
    }

    /// Session time where the audio that is still waiting begins.
    pub fn pending_start(&self) -> Option<f64> {
        (!self.buf.is_empty()).then(|| (self.pos - self.buf.len()) as f64 / RATE as f64)
    }

    /// Loudness of each frame since the last call.
    pub fn take_meter(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.meter)
    }

    pub fn push(&mut self, mut samples: &[f32], out: &mut Vec<AudioChunk>) {
        while !samples.is_empty() {
            let take = (FRAME - self.partial.len()).min(samples.len());
            self.partial.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.partial.len() == FRAME {
                let frame = std::mem::take(&mut self.partial);
                self.push_frame(&frame, out);
                self.partial = frame;
                self.partial.clear();
            }
        }
    }

    fn push_frame(&mut self, frame: &[f32], out: &mut Vec<AudioChunk>) {
        let rms = (frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).sqrt();
        self.pos += FRAME;
        self.meter.push(rms);
        let dead = rms <= self.silence_rms;
        if self.buf.is_empty() && dead {
            return;
        }
        // Halves about every 4 seconds.
        self.loudness = rms.max(self.loudness * 0.995);
        let pause = dead || rms < self.loudness * 0.1;
        self.pause_run = if pause { self.pause_run + 1 } else { 0 };
        self.dead_run = if dead { self.dead_run + 1 } else { 0 };
        self.buf.extend_from_slice(frame);
        self.levels.push(rms);

        if self.dead_run >= STOPPED_FRAMES
            || (self.buf.len() >= MIN_CHUNK && self.pause_run >= PAUSE_FRAMES)
        {
            self.flush(out);
        } else if self.buf.len() >= MAX_CHUNK {
            self.cut(out);
        }
    }

    /// Sends everything pending and starts clean. For natural pauses and end of recording.
    pub fn flush(&mut self, out: &mut Vec<AudioChunk>) {
        let len = self.buf.len();
        self.emit(len, out);
        self.buf.clear();
        self.levels.clear();
        (self.pause_run, self.dead_run) = (0, 0);
        self.overlapped = false;
    }

    /// Sends pending audio while speech is still going on, repeating a little of it in the
    /// next chunk so that no word is lost at the cut.
    pub fn cut(&mut self, out: &mut Vec<AudioChunk>) {
        if self.buf.len() <= CUT_WINDOW + OVERLAP {
            return self.flush(out);
        }
        let first = (self.buf.len() - CUT_WINDOW) / FRAME;
        let quietest = (first..self.levels.len())
            .min_by(|&a, &b| self.levels[a].total_cmp(&self.levels[b]))
            .unwrap_or(first);
        let cut = (quietest * FRAME).max(FRAME);
        self.emit(cut, out);
        let keep_from = (cut - OVERLAP) / FRAME;
        self.buf.drain(..keep_from * FRAME);
        self.levels.drain(..keep_from);
        self.overlapped = true;
    }

    fn emit(&mut self, len: usize, out: &mut Vec<AudioChunk>) {
        let loud = self.levels[..len / FRAME]
            .iter()
            .filter(|&&l| l > self.silence_rms)
            .count();
        if loud >= MIN_LOUD_FRAMES {
            out.push(AudioChunk {
                start: (self.pos - self.buf.len()) as f64 / RATE as f64,
                samples: self.buf[..len].to_vec(),
                overlaps_previous: self.overlapped,
                energy: Vec::new(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f64) -> Vec<f32> {
        let n = (seconds * RATE as f64) as usize;
        (0..n).map(|i| (i as f32 * 0.2).sin() * 0.2).collect()
    }

    fn run(parts: &[(f64, bool)]) -> (Chunker, Vec<AudioChunk>) {
        let (mut c, mut out) = (Chunker::new(0.0005), Vec::new());
        for &(secs, loud) in parts {
            if loud {
                c.push(&tone(secs), &mut out);
            } else {
                c.push(&vec![0.0; (secs * RATE as f64) as usize], &mut out);
            }
        }
        (c, out)
    }

    #[test]
    fn dead_silence_and_clicks_produce_nothing() {
        let (c, out) = run(&[(60.0, false), (0.1, true), (10.0, false)]);
        assert!(out.is_empty());
        assert!((c.samples() as f64 / RATE as f64 - 70.1).abs() < 0.001);
    }

    #[test]
    fn splits_on_a_pause_after_the_minimum_length() {
        let (_, out) = run(&[(10.0, true), (1.0, false), (6.0, true), (1.0, false)]);
        assert_eq!(out.len(), 1, "the pause at 10 s comes too early to split");
        assert!((17.0..18.1).contains(&out[0].end()));
        assert!(!out[0].overlaps_previous);
    }

    #[test]
    fn nonstop_speech_is_cut_with_overlap_and_loses_no_audio() {
        let (mut c, mut out) = run(&[(100.0, true)]);
        c.flush(&mut out);
        for pair in out.windows(2) {
            assert!(pair[1].overlaps_previous);
            let overlap = pair[0].end() - pair[1].start;
            assert!((0.9..1.1).contains(&overlap), "overlap was {overlap}");
        }
        assert!(out.iter().all(|c| c.samples.len() <= MAX_CHUNK));
        assert!((out.last().unwrap().end() - 100.0).abs() < 0.05);
    }

    #[test]
    fn stopping_playback_sends_a_short_chunk_with_the_right_time() {
        let (_, out) = run(&[(30.0, false), (4.0, true), (5.0, false)]);
        assert_eq!(out.len(), 1);
        assert!((out[0].start - 30.0).abs() < 0.05);
    }

    #[test]
    fn quiet_playback_is_still_captured() {
        let (mut c, mut out) = (Chunker::new(0.0005), Vec::new());
        let quiet: Vec<f32> = tone(5.0).iter().map(|s| s * 0.02).collect();
        c.push(&quiet, &mut out);
        c.flush(&mut out);
        assert_eq!(out.len(), 1);
    }
}
