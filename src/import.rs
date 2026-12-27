//! Turns recordings that already exist into notes. It has a transcriber of its own, so that a
//! lecture can be recorded meanwhile.

use crate::audio::file::AudioFile;
use crate::audio::{FrontEnd, Input};
use crate::config::{Config, Settings};
use crate::engine::{Engine, Msg};
use crate::events::{Emit, Event};
use crate::media::{Video, VideoTime};
use crate::session;
use anyhow::{Result, anyhow, bail};
use crossbeam_channel::{Sender, bounded};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// The folder that these notes are filed under.
const FOLDER: &str = "Imported files";
/// Chunks that wait to be transcribed. Few, so that progress and stopping work.
const WAITING: usize = 2;

static RUNNING: Mutex<()> = Mutex::new(());
static STOP: AtomicBool = AtomicBool::new(false);

pub fn is_running() -> bool {
    RUNNING.try_lock().is_err()
}

pub fn stop() {
    STOP.store(true, Ordering::Relaxed);
}

/// Works through the files. One that fails is reported and does not stop the rest.
pub fn run(cfg: &Config, files: &[PathBuf], emit: &Emit) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let Ok(_running) = RUNNING.try_lock() else {
        bail!("Other files are being worked on, wait until they are done");
    };
    STOP.store(false, Ordering::Relaxed);
    let settings = Settings::fixed(cfg.clone());
    let mut failed = Vec::new();
    for (n, file) in files.iter().enumerate() {
        let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let left = files.len() - n - 1;
        let progress =
            |percent| emit(Event::Importing { name: name.clone(), percent, left });
        progress(0);
        if let Err(e) = import(&settings, file, &progress, emit) {
            tracing::error!("Cannot import {}: {e:#}", file.display());
            failed.push(format!("{name}: {e:#}"));
        }
        if STOP.load(Ordering::Relaxed) {
            break;
        }
    }
    emit(Event::Importing { name: String::new(), percent: 100, left: 0 });
    match failed.is_empty() {
        true => Ok(()),
        false => Err(anyhow!("{}", failed.join(". "))),
    }
}

fn import(settings: &Settings, file: &Path, progress: &(dyn Fn(u64) + Sync), emit: &Emit) -> Result<()> {
    // The live view belongs to the recording.
    let quiet = |event| {
        if let Event::Problem { .. } | Event::Saved { finished: true, .. } = event {
            emit(event);
        }
    };
    let saved = std::thread::scope(|scope| {
        let (tx, rx) = bounded(WAITING);
        let engine = scope.spawn(|| Engine::new(settings, &quiet).run(rx));
        let fed = feed(file, &settings.get(), &tx, progress);
        drop(tx);
        let saved = engine.join().map_err(|_| anyhow!("Transcription crashed, see the log"))?;
        fed.map(|()| saved)
    })?;
    if saved.is_none() && !STOP.load(Ordering::Relaxed) {
        bail!("No speech was found");
    }
    Ok(())
}

/// Sends a file to a transcriber. Whatever was heard until `stop` is still written down.
pub fn feed(
    file: &Path,
    cfg: &Config,
    tx: &Sender<Msg>,
    progress: &(dyn Fn(u64) + Sync),
) -> Result<()> {
    // Closes the transcriber in any case.
    let result = feed_all(file, cfg, tx, progress);
    let _ = tx.send(Msg::Quit);
    result
}

/// Phones and call apps reuse names like "recording", and one must never replace another.
fn free_title(notes: &Path, stem: &str) -> String {
    // Room for the number, because long names are cut.
    let stem: String = stem.chars().take(90).collect();
    let taken = |title: &str| {
        let name = session::file_name(title);
        notes.join(FOLDER).join(format!("{name}.md")).exists()
            || notes.join(session::TRANSCRIPTS).join(FOLDER).join(format!("{name}.txt")).exists()
    };
    let mut title = stem.clone();
    let mut n = 2;
    while taken(&title) {
        title = format!("{stem} ({n})");
        n += 1;
    }
    title
}

fn feed_all(
    file: &Path,
    cfg: &Config,
    tx: &Sender<Msg>,
    progress: &(dyn Fn(u64) + Sync),
) -> Result<()> {
    let mut audio = AudioFile::open(file)?;
    let input = Input { rate: audio.rate, channels: audio.channels, microphone: false };
    let mut front = FrontEnd::new(cfg.silence_rms, &[input])?;
    let gone = |_| anyhow!("Transcription stopped, see the log");
    tx.send(Msg::Begin(chrono::Local::now(), cfg.kind)).map_err(gone)?;
    let title = free_title(&cfg.output_dir, &file.file_stem().unwrap_or_default().to_string_lossy());
    let video = Video { title, author: FOLDER.to_owned() };
    tx.send(Msg::Video { video, at: 0.0 }).map_err(gone)?;
    let mut chunks = Vec::new();
    loop {
        let samples = if STOP.load(Ordering::Relaxed) { None } else { audio.read()? };
        let ended = samples.is_none();
        match samples {
            Some(samples) => front.push(0, samples.into_iter(), &mut chunks)?,
            None => front.flush(&mut chunks),
        }
        for chunk in chunks.drain(..) {
            if audio.length > 0.0 {
                progress(((chunk.start / audio.length * 100.0) as u64).min(99));
            }
            let video_time = Some(VideoTime { start: chunk.start, rate: 1.0 });
            tx.send(Msg::Audio { chunk, video_time }).map_err(gone)?;
        }
        if ended {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_with_the_same_name_stay_apart() {
        let dir = std::env::temp_dir().join(format!("lecturenexus-import-{}", std::process::id()));
        let long = "x".repeat(200);
        std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
        std::fs::create_dir_all(dir.join(session::TRANSCRIPTS).join(FOLDER)).unwrap();
        assert_eq!(free_title(&dir, "call"), "call");
        std::fs::write(dir.join(FOLDER).join("call.md"), "").unwrap();
        std::fs::write(dir.join("transcripts").join(FOLDER).join("call (2).txt"), "").unwrap();
        assert_eq!(free_title(&dir, "call"), "call (3)");
        let first = session::file_name(&free_title(&dir, &long));
        std::fs::write(dir.join(FOLDER).join(format!("{first}.md")), "").unwrap();
        assert_ne!(session::file_name(&free_title(&dir, &long)), first);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
