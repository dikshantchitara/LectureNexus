//! Consumer thread: transcribes chunks with Whisper and writes the notes.

use crate::audio::chunker::{AudioChunk, RATE};
use crate::audio::voices::Voices;
use crate::config::{self, AUTO, Config, Make, Settings, Style};
use crate::events::{Emit, Event, Line};
use crate::library;
use crate::media::{Video, VideoTime};
use crate::nlp::text::is_hinglish;
use crate::nlp::{NoteEngine, exporter};
use crate::session::{self, Segment, Session};
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use crossbeam_channel::Receiver;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

pub enum Msg {
    Begin(DateTime<Local>, Style, Make),
    /// A video names the whole recording.
    Title(Video),
    /// The audio that follows belongs to this video. `at` is the recording time in seconds.
    Video { video: Video, at: f64 },
    Audio { chunk: AudioChunk, video_time: Option<VideoTime> },
    /// Seconds of audio dropped because the queue was full.
    Skipped(f64),
    /// The user marked this moment. `in_video` is its place in the video that plays.
    Mark { at: f64, in_video: Option<f64> },
    Save,
    /// With the video that was recorded, if there is one.
    Finish(Option<PathBuf>),
    Quit,
}

/// Set when the graphics card failed. The processor does the rest until the app is started again.
static CARD_FAILED: AtomicBool = AtomicBool::new(false);

/// The graphics card for speech recognition, by its place in Whisper's list.
fn speech_card() -> Option<i32> {
    if CARD_FAILED.load(Ordering::Relaxed) {
        return None;
    }
    #[cfg(feature = "vulkan")]
    return crate::graphics::own_card();
    #[cfg(not(feature = "vulkan"))]
    cfg!(feature = "cuda").then_some(0)
}

/// Without them, Whisper prints everything it hears.
fn quiet_params<'a, 'b>() -> FullParams<'a, 'b> {
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params
}

struct Model {
    path: PathBuf,
    whisper: WhisperState,
    on_card: bool,
}

impl Model {
    fn load(path: PathBuf) -> Result<Self> {
        if let Some(card) = speech_card() {
            match Self::load_on(&path, Some(card)) {
                Ok(model) => return Ok(model),
                Err(e) => {
                    tracing::warn!("The graphics card cannot do speech recognition, the processor does it: {e:#}");
                    CARD_FAILED.store(true, Ordering::Relaxed);
                }
            }
        }
        Self::load_on(&path, None)
    }

    fn load_on(path: &Path, card: Option<i32>) -> Result<Self> {
        let loading = Instant::now();
        let mut params = WhisperContextParameters::default();
        params.use_gpu(card.is_some()).gpu_device(card.unwrap_or(0));
        let ctx = WhisperContext::new_with_params(path, params)
            .with_context(|| format!("Cannot load the speech model {}", path.display()))?;
        let mut whisper = ctx.create_state().context("Cannot start Whisper")?;
        if card.is_some() {
            // The driver prepares the card at the first use, which takes many seconds after an update.
            // It must not happen in the lecture. It also shows whether the card works at all.
            whisper.full(quiet_params(), &[0.0; RATE * 11 / 10]).context("The first try failed")?;
        }
        let place = if card.is_some() { "graphics card" } else { "processor" };
        tracing::info!("Loaded {} for the {place} in {:.1?}", path.display(), loading.elapsed());
        Ok(Self { path: path.to_owned(), whisper, on_card: card.is_some() })
    }

    fn name(&self) -> String {
        self.path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }
}

/// How sure the English model must be of its words, as the mean logarithm of their chances. On clear
/// English it is above -0.15, and on Hindi, which it takes for English, below -0.25.
const SURE: f32 = -0.2;

/// Speech has pauses, but the silent ones are cut out. This many seconds without words are suspicious.
const UNHEARD: f64 = 5.0;

/// From this number on, the parts of a text are no words any more, in all Whisper models.
const END: i32 = 50_256;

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
    make: Make,
    /// Recording time at which the current document began.
    began_at: f64,
    session: Option<Session>,
    /// Tells who speaks. Loaded for the first meeting.
    voices: Option<Voices>,
    /// The number of the first new voice in this document.
    first_voice: usize,
    skipped: f64,
    /// Marks from before the first words.
    marks: Vec<(f64, Option<f64>)>,
    /// When a save last happened, and whether there is anything new since.
    saved: Instant,
    unsaved: bool,
    last_path: Option<PathBuf>,
    /// For live audio: take the quick way when speech is waiting, instead of falling behind.
    pub keep_up: bool,
    behind: bool,
    /// What was spoken last, when the languages are told apart: English, or a mix with Hindi.
    in_english: bool,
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
            make: Make::Notes,
            began_at: 0.0,
            session: None,
            voices: None,
            first_voice: 1,
            skipped: 0.0,
            marks: Vec::new(),
            saved: Instant::now(),
            unsaved: false,
            last_path: None,
            keep_up: false,
            behind: false,
            in_english: false,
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
                Msg::Begin(started, style, make) => {
                    self.close();
                    (self.style, self.make) = (style, make);
                    (self.started, self.video, self.began_at) = (started, None, 0.0);
                }
                Msg::Title(video) => {
                    // The first words can be faster than the player.
                    if self.session.is_none() {
                        let video = session::unique(&self.settings.get().output_dir, video);
                        (self.emit)(Event::Video { video: video.clone() });
                        self.video = Some(video);
                    }
                }
                Msg::Mark { at, in_video } => match &mut self.session {
                    Some(session) => {
                        if let Err(e) = session.mark(at, in_video) {
                            self.report("Cannot write down the mark", &e);
                        }
                    }
                    None => self.marks.push((at, in_video)),
                },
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
                Msg::Finish(film) => {
                    self.finish(film);
                    (self.emit)(Event::Ended);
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

    /// Ends the recording. Its video goes next to the note, under the same name.
    fn finish(&mut self, film: Option<PathBuf>) {
        let note = self.session.as_ref().map(|s| s.notes_path.clone());
        if note.is_none() && self.make.notes() {
            let text = match &film {
                Some(_) => "No speech was heard, so there is only the video",
                None => "No speech was heard, so there are no notes",
            };
            (self.emit)(Event::Problem { text: text.into() });
        }
        let kept = film.map(|film| {
            let root = self.settings.get().output_dir.clone();
            let place = match &note {
                Some(note) => note.with_extension("mp4"),
                None => session::video_place(&root, self.video.as_ref(), self.style, self.started),
            };
            library::keep_video(&film, &place).map(|()| place)
        });
        self.close();
        match kept {
            Some(Err(e)) => self.report("The video could not be put in its folder", &e),
            Some(Ok(path)) => {
                tracing::info!("Saved {}", path.display());
                if note.is_none() {
                    (self.emit)(Event::Saved { path: path.clone(), finished: true });
                    self.last_path = Some(path);
                }
            }
            None => {}
        }
    }

    /// Saves and lets go of the current document.
    fn close(&mut self) {
        self.save(true);
        self.session = None;
        if let Some(voices) = &mut self.voices {
            voices.forget();
        }
        self.unsaved = false;
        self.skipped = 0.0;
        self.marks.clear();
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
        if self.style == Style::Meeting && cfg.speakers && self.voices.is_none() {
            match config::voice_model().and_then(|model| Voices::load(&model)) {
                Ok(voices) => self.voices = Some(voices),
                Err(e) => tracing::error!("Voices are not told apart: {e:#}"),
            }
        }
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
                        let number = |v: &String| v.strip_prefix("Speaker ")?.parse::<usize>().ok();
                        self.first_voice = s.voices.iter().filter_map(number).max().unwrap_or(0) + 1;
                        self.session.insert(s)
                    }
                    Err(e) => return self.report("Cannot create the notes files", &e),
                }
            }
        };
        session.skipped += std::mem::take(&mut self.skipped);
        for (at, in_video) in self.marks.drain(..) {
            if let Err(e) = session.mark(at, in_video) {
                tracing::error!("Cannot write down the mark: {e:#}");
            }
        }
        self.unsaved = true;
        let (start, rate) = video_time.map_or((chunk.start, 1.0), |v| (v.start, v.rate));
        let mut voices = self.voices.as_mut().filter(|_| self.style == Style::Meeting && cfg.speakers);
        let first = self.first_voice;
        let speaker = |s: &Segment| {
            let (from, to) = ((s.start - start) / rate, (s.end - start) / rate);
            let side = chunk.speaker(from, to);
            let voices = voices.as_mut().filter(|_| side != Some("Me"));
            let voice = voices.and_then(|voices| {
                let who = voices.who(chunk.part(from, to));
                who.inspect_err(|e| tracing::warn!("Cannot tell who speaks: {e:#}")).ok().flatten()
            });
            voice.map(|n| format!("Speaker {}", first + n)).or(side.map(str::to_owned))
        };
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
            return Ok(self.transcribe_as(cfg, &cfg.language, chunk, video_time)?.0);
        }
        // Teachers switch in the middle of a sentence, so each chunk is judged by its words.
        // The Hinglish model writes both, but the English one makes fewer mistakes in English.
        // Most lectures stay with one language, so the one heard last is tried first, and the other
        // model only works when that one is not enough.
        let mut english = None;
        if self.in_english {
            let (heard, sure) = self.transcribe_as(cfg, "en", chunk, video_time)?;
            // Where the speech turns into Hindi, this model can stop in the middle, sure of the rest.
            let end = video_time.map_or(chunk.end(), |v| v.start + (chunk.end() - chunk.start) * v.rate);
            if sure > SURE && heard.last().is_some_and(|s| s.end + UNHEARD > end) {
                return Ok(heard);
            }
            english = Some(heard);
        }
        let (heard, _) = self.transcribe_as(cfg, "hinglish", chunk, video_time)?;
        if heard.is_empty() {
            return Ok(heard);
        }
        self.in_english = !is_hinglish(heard.iter().map(|s| s.text.as_str()));
        if self.behind || !self.in_english {
            return Ok(heard);
        }
        let english = match english {
            Some(english) => english,
            None => self.transcribe_as(cfg, "en", chunk, video_time)?.0,
        };
        Ok(if english.is_empty() { heard } else { english })
    }

    /// Also returns how sure the model is of its words, see [`SURE`].
    fn transcribe_as(
        &mut self,
        cfg: &Config,
        language: &str,
        chunk: &AudioChunk,
        video_time: Option<VideoTime>,
    ) -> Result<(Vec<Segment>, f32)> {
        let mut model = self.model(cfg, language)?;
        // The Hinglish model was trained to answer the English prompt in Roman script.
        let prompt = if language == "hinglish" { "en" } else { language };

        let mut params = quiet_params();
        params.set_n_threads(cfg.whisper_threads() as i32);
        params.set_language(Some(prompt));
        // Chunks are independent, so one bad decode cannot spread into the next.
        params.set_no_context(true);
        params.set_suppress_nst(true);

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
        let mut done = model.whisper.full(params.clone(), samples);
        if let (Err(e), true) = (&done, model.on_card) {
            tracing::warn!("The graphics card stopped working, the processor goes on: {e}");
            CARD_FAILED.store(true, Ordering::Relaxed);
            // What a broken driver holds cannot be given back without asking it again.
            self.models.drain(..).for_each(std::mem::forget);
            model = self.model(cfg, language)?;
            done = model.whisper.full(params, samples);
        }
        done?;
        let seconds = chunk.end() - chunk.start;
        tracing::info!(
            "Transcribed {seconds:.1}s of audio at {:.0}s in {:.1?} ({language})",
            chunk.start,
            started.elapsed()
        );

        let (start, rate) = video_time.map_or((chunk.start, 1.0), |v| (v.start, v.rate));
        // Whisper counts in hundredths of a second and can run past the end of the audio.
        let time = |t: i64| start + (t as f64 / 100.0).clamp(0.0, seconds) * rate;
        // Without the marks for times and the end, which say nothing about the words.
        let words = model.whisper.as_iter().flat_map(|s| (0..s.n_tokens()).filter_map(move |n| s.get_token(n).map(|t| (t.token_id(), t.token_probability()))));
        let chances: Vec<f32> = words.filter(|(id, _)| *id < END).map(|(_, p)| p.max(1e-6).ln()).collect();
        let sure = chances.iter().sum::<f32>() / chances.len().max(1) as f32;
        let segments: Result<Vec<Segment>> = model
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
            .collect();
        Ok((segments?, sure))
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
            marks: &s.marks,
            pages: 0,
        };
        let cfg = self.settings.get();
        // Also set after a failure, so that a full disk is retried at the normal pace.
        self.saved = Instant::now();
        let written = NoteEngine::new(&cfg).and_then(|notes| {
            let markdown = exporter::render(&header, &notes.build(&s.segments).with_speakers(&s.voices));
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
