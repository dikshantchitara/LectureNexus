//! Consumer thread: transcribes chunks with Whisper and writes the notes.

use crate::audio::chunker::{AudioChunk, RATE};
use crate::config::{AUTO, Config, Settings, Style};
use crate::events::{Emit, Event, Line};
use crate::library;
use crate::media::{Video, VideoTime};
use crate::nlp::text::is_hinglish;
use crate::nlp::{NoteEngine, exporter};
use crate::session::{Segment, Session};
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use crossbeam_channel::Receiver;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

pub enum Msg {
    Begin(DateTime<Local>, Style),
    /// The audio that follows belongs to this video. `at` is the recording time in seconds.
    Video { video: Video, at: f64 },
    Audio { chunk: AudioChunk, video_time: Option<VideoTime> },
    /// Seconds of audio dropped because the queue was full.
    Skipped(f64),
    Save,
    Finish,
    Quit,
}

struct Model {
    path: PathBuf,
    whisper: WhisperState,
}

impl Model {
    fn load(path: PathBuf) -> Result<Self> {
        let loading = Instant::now();
        let ctx = WhisperContext::new_with_params(&path, WhisperContextParameters::default())
            .with_context(|| format!("Cannot load the speech model {}", path.display()))?;
        let whisper = ctx.create_state().context("Cannot start Whisper")?;
        tracing::info!("Loaded {} in {:.1?}", path.display(), loading.elapsed());
        Ok(Self { path, whisper })
    }

    fn name(&self) -> String {
        self.path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }
}

/// The languages a setting needs models for.
fn languages(cfg: &Config) -> Vec<&str> {
    if cfg.language == AUTO { vec!["hinglish", "en"] } else { vec![&cfg.language] }
}

pub struct Engine<'a> {
    settings: &'a Settings,
    emit: &'a Emit<'a>,
    /// The models in use: one, or two while switching between English and Hinglish.
    models: Vec<Model>,
    /// When recording began. A document is only created once there is something to put in it.
    started: DateTime<Local>,
    video: Option<Video>,
    style: Style,
    /// Recording time at which the current document began.
    began_at: f64,
    session: Option<Session>,
    skipped: f64,
    /// When a save last happened, and whether there is anything new since.
    saved: Instant,
    unsaved: bool,
    last_path: Option<PathBuf>,
    /// For live audio: take the quick way when speech is waiting, instead of falling behind.
    pub keep_up: bool,
    behind: bool,
}

impl<'a> Engine<'a> {
    pub fn new(settings: &'a Settings, emit: &'a Emit<'a>) -> Self {
        whisper_rs::install_logging_hooks();
        let mut engine = Self {
            settings,
            emit,
            models: Vec::new(),
            started: Local::now(),
            video: None,
            style: Style::Exam,
            began_at: 0.0,
            session: None,
            skipped: 0.0,
            saved: Instant::now(),
            unsaved: false,
            last_path: None,
            keep_up: false,
            behind: false,
        };
        // Loaded ahead of time, so the first words appear quickly.
        let cfg = settings.get();
        for language in languages(&cfg) {
            if let Err(e) = engine.model(&cfg, language) {
                engine.report("Speech recognition is not ready", &e);
            }
        }
        engine
    }

    /// Works until `Msg::Quit` and returns the last notes file written.
    pub fn run(mut self, rx: Receiver<Msg>) -> Option<PathBuf> {
        let mut busy = false;
        while let Ok(msg) = rx.recv() {
            if !busy {
                busy = true;
                (self.emit)(Event::Busy { busy });
            }
            match msg {
                Msg::Begin(started, style) => {
                    self.close();
                    self.style = style;
                    (self.started, self.video, self.began_at) = (started, None, 0.0);
                }
                Msg::Video { video, at } => {
                    self.close();
                    tracing::info!("Now recording \"{}\"", video.title);
                    (self.emit)(Event::Video { video: video.clone() });
                    (self.video, self.began_at) = (Some(video), at);
                    // Named by video, so only a later untitled part would use this.
                    self.started = Local::now();
                }
                Msg::Audio { chunk, video_time } => {
                    self.behind = self.keep_up && rx.len() >= 2;
                    self.add(chunk, video_time);
                }
                Msg::Skipped(seconds) => self.skipped += seconds,
                Msg::Save => {
                    if !self.save(false) {
                        (self.emit)(Event::Problem { text: "No speech to save yet".into() });
                    }
                }
                Msg::Finish => {
                    if self.session.is_none() {
                        let text = "No speech was heard, so there are no notes".into();
                        (self.emit)(Event::Problem { text });
                    }
                    self.close();
                }
                Msg::Quit => {
                    self.close();
                    break;
                }
            }
            if rx.is_empty() {
                busy = false;
                (self.emit)(Event::Busy { busy });
            }
        }
        self.last_path
    }

    /// The model for a language, loaded on first use.
    fn model(&mut self, cfg: &Config, language: &str) -> Result<&mut Model> {
        let path = cfg.find_model(language)?;
        let at = match self.models.iter().position(|m| m.path == path) {
            Some(at) => at,
            None => {
                // The language can be switched at any time. Free what is no longer needed first.
                let wanted: Vec<PathBuf> =
                    languages(cfg).into_iter().filter_map(|l| cfg.find_model(l).ok()).collect();
                self.models.retain(|m| wanted.contains(&m.path));
                self.models.push(Model::load(path)?);
                self.models.len() - 1
            }
        };
        Ok(&mut self.models[at])
    }

    /// Saves and lets go of the current document.
    fn close(&mut self) {
        self.save(true);
        self.session = None;
        self.unsaved = false;
        self.skipped = 0.0;
    }

    fn add(&mut self, chunk: AudioChunk, video_time: Option<VideoTime>) {
        let cfg = self.settings.get();
        let segments = match self.transcribe(&cfg, &chunk, video_time) {
            Ok(segments) if segments.is_empty() => return,
            Ok(segments) => segments,
            Err(e) => {
                self.skipped += chunk.end() - chunk.start;
                return self.report("Transcription failed", &e);
            }
        };
        let session = match &mut self.session {
            Some(s) => s,
            None => {
                let opened = Session::open(
                    &cfg.output_dir,
                    self.video.clone(),
                    self.style,
                    self.started,
                    self.began_at,
                );
                match opened {
                    Ok(s) => {
                        self.saved = Instant::now();
                        self.session.insert(s)
                    }
                    Err(e) => return self.report("Cannot create the notes files", &e),
                }
            }
        };
        session.skipped += std::mem::take(&mut self.skipped);
        self.unsaved = true;
        let (start, rate) = video_time.map_or((chunk.start, 1.0), |v| (v.start, v.rate));
        let speaker = |s: &Segment| chunk.speaker((s.start - start) / rate, (s.end - start) / rate);
        match session.append(segments, chunk.overlaps_previous, video_time.is_some(), speaker) {
            Ok(added) => match NoteEngine::new(&cfg) {
                Ok(notes) => {
                    let line = |(s, cues): (crate::nlp::text::Sentence, _)| Line {
                        start: s.start,
                        text: s.text,
                        cues,
                    };
                    let lines = notes.live(&added).into_iter().map(line).collect();
                    (self.emit)(Event::Lines { lines });
                }
                Err(e) => self.report("Cannot read the cue phrases", &e),
            },
            Err(e) => self.report("Cannot write the transcript", &e),
        }
        let every = Duration::from_secs(cfg.autosave_minutes * 60);
        if !every.is_zero() && self.saved.elapsed() >= every {
            self.save(false);
        }
    }

    fn transcribe(
        &mut self,
        cfg: &Config,
        chunk: &AudioChunk,
        video_time: Option<VideoTime>,
    ) -> Result<Vec<Segment>> {
        if cfg.language != AUTO {
            return self.transcribe_as(cfg, &cfg.language, chunk, video_time);
        }
        // Teachers switch in the middle of a sentence, so each chunk is judged by its words.
        // The Hinglish model writes both, but the English one makes fewer mistakes in English.
        let heard = self.transcribe_as(cfg, "hinglish", chunk, video_time)?;
        if self.behind || heard.is_empty() || is_hinglish(heard.iter().map(|s| s.text.as_str())) {
            return Ok(heard);
        }
        let english = self.transcribe_as(cfg, "en", chunk, video_time)?;
        Ok(if english.is_empty() { heard } else { english })
    }

    fn transcribe_as(
        &mut self,
        cfg: &Config,
        language: &str,
        chunk: &AudioChunk,
        video_time: Option<VideoTime>,
    ) -> Result<Vec<Segment>> {
        let model = self.model(cfg, language)?;
        // The Hinglish model was trained to answer the English prompt in Roman script.
        let prompt = if language == "hinglish" { "en" } else { language };

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(cfg.whisper_threads() as i32);
        params.set_language(Some(prompt));
        // Chunks are independent, so one bad decode cannot spread into the next.
        params.set_no_context(true);
        params.set_suppress_nst(true);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        // Whisper ignores input shorter than a second.
        let mut padded;
        let samples = if chunk.samples.len() < RATE * 11 / 10 {
            padded = chunk.samples.clone();
            padded.resize(RATE * 11 / 10, 0.0);
            &padded
        } else {
            &chunk.samples
        };
        let started = Instant::now();
        model.whisper.full(params, samples)?;
        let seconds = chunk.end() - chunk.start;
        tracing::info!(
            "Transcribed {seconds:.1}s of audio at {:.0}s in {:.1?} ({language})",
            chunk.start,
            started.elapsed()
        );

        let (start, rate) = video_time.map_or((chunk.start, 1.0), |v| (v.start, v.rate));
        // Whisper counts in hundredths of a second and can run past the end of the audio.
        let time = |t: i64| start + (t as f64 / 100.0).clamp(0.0, seconds) * rate;
        model
            .whisper
            .as_iter()
            .map(|s| {
                Ok(Segment {
                    start: time(s.start_timestamp()),
                    end: time(s.end_timestamp()),
                    text: s.to_str_lossy()?.trim().to_owned(),
                })
            })
            .filter(|s| s.as_ref().map_or(true, |s| !s.text.is_empty()))
            .collect()
    }

    /// Returns false when there is nothing to save. Failures are reported.
    fn save(&mut self, finished: bool) -> bool {
        let Some(s) = self.session.as_ref().filter(|s| !s.segments.is_empty()) else {
            return false;
        };
        let header = exporter::Header {
            video: s.video.as_ref(),
            style: s.style,
            started: s.started,
            duration: s.end(),
            model: &self.models.iter().map(Model::name).collect::<Vec<_>>().join(", "),
            skipped: s.skipped,
        };
        let cfg = self.settings.get();
        // Also set after a failure, so that a full disk is retried at the normal pace.
        self.saved = Instant::now();
        let written = NoteEngine::new(&cfg).and_then(|notes| {
            let markdown = exporter::render(&header, &notes.build(&s.segments));
            // The folder can change in the middle of a lecture, which stays where it began.
            library::save_generated(&s.root, &s.notes_path, &markdown)
        });
        match written {
            Ok(path) => {
                self.unsaved = false;
                tracing::info!("Saved {}", path.display());
                (self.emit)(Event::Saved { path: path.clone(), finished });
                self.last_path = Some(path);
            }
            Err(e) => self.report("Cannot save notes", &e),
        }
        true
    }

    fn report(&self, what: &str, error: &anyhow::Error) {
        tracing::error!("{what}: {error:#}");
        (self.emit)(Event::Problem { text: format!("{what}: {error:#}") });
    }
}
