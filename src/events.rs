use crate::media::Video;
use crate::nlp::cue_detector::Cues;
use serde::Serialize;
use std::path::PathBuf;

/// What the worker threads tell the app.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    /// Loudness of recent 30 ms frames, 0 to 1.
    Levels { values: Vec<f32> },
    /// Transcription started or caught up.
    Busy { busy: bool },
    /// With automatic recording on: a video started, or nothing has played for a while.
    PlaybackStarted,
    PlaybackEnded,
    /// A different video is being recorded.
    Video { video: Video },
    Lines { lines: Vec<Line> },
    /// `finished` means the document is complete for now, not just autosaved.
    Saved { path: PathBuf, finished: bool },
    /// Exam notes are being written for this note, or are done.
    Studying { path: PathBuf, on: bool },
    /// Progress of a download, in percent.
    Downloading { percent: u64 },
    Problem { text: String },
    /// The problem reported last is over.
    Recovered,
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub start: f64,
    pub text: String,
    pub cues: Cues,
}

pub type Emit<'a> = dyn Fn(Event) + Send + Sync + 'a;
