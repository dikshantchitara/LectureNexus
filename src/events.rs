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
    /// The video that is being recorded is this large.
    Filming { bytes: u64 },
    /// The video ended by itself. `stop` means that the recording must end with it.
    VideoEnded { text: String, stop: bool },
    Lines { lines: Vec<Line> },
    /// `finished` means the document is complete for now, not just autosaved.
    Saved { path: PathBuf, finished: bool },
    /// A recording is over, and everything it leaves behind is saved.
    Ended,
    /// A language model is writing notes for this one, with so many steps done, or has stopped.
    Studying { path: PathBuf, on: bool, done: usize, steps: usize },
    /// Another document is being made from a note, or is done.
    Making { path: PathBuf, name: String, on: bool },
    /// What a language model wrote is ready. The name is that of the document, or "notes".
    Written { path: PathBuf, name: String },
    /// It could not be written. `asked` is whether the user wanted it just now.
    NotWritten { path: PathBuf, name: String, text: String, asked: bool },
    /// Too little was said for a language model to write notes from it.
    TooShort { path: PathBuf },
    /// This many recordings still miss something that is written in the background.
    Waiting { left: usize },
    /// A model was tried out. `grade` is from 0 to 100.
    Tested { service: &'static str, model: String, seconds: f64, grade: Option<u32> },
    /// A file is being turned into notes. An empty name means that all are done.
    Importing { name: String, percent: u64, left: usize },
    /// So many cards that were learned before should be seen again.
    CardsDue { count: usize },
    /// There is a new version of the app.
    UpdateFound { version: String },
    /// Progress of fetching it, in percent.
    Updating { percent: u64 },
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
