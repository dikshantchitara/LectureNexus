//! Turns recordings that already exist into notes. It has a transcriber of its own, so that a
//! lecture can be recorded meanwhile.

use crate::audio::file::AudioFile;
use crate::audio::{FrontEnd, Input};
use crate::config::{Config, Make, Settings};
use crate::documents;
use crate::engine::{Engine, Msg};
use crate::events::{Emit, Event};
use crate::library;
use crate::media::{Video, VideoTime};
use crate::session;
use anyhow::{Result, anyhow, bail, ensure};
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
    if documents::is_document(file) {
        let note = library::add_document(&settings.get(), file, progress)?;
        emit(Event::Saved { path: note, finished: true });
        return Ok(());
    }
    // The live view belongs to the recording.
    let quiet = |event| {
        if let Event::Problem { .. } = event {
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
    let Some(mut note) = saved else {
        ensure!(STOP.load(Ordering::Relaxed), "No speech was found");
        return Ok(());
    };
    // A video from the library gets its note right next to it.
    let root = &settings.get().output_dir;
    if let Ok(video) = file.strip_prefix(root) {
        let text = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
        note = library::relocate(root, &note, &text(video.parent().map(|p| p.as_os_str())), &text(video.file_stem()))?;
    }
    emit(Event::Saved { path: note, finished: true });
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
    tx.send(Msg::Begin(chrono::Local::now(), cfg.kind, Make::Notes)).map_err(gone)?;
    let title = session::title_of(&file.file_stem().unwrap_or_default().to_string_lossy());
    let video = session::unique(&cfg.output_dir, Video { title, author: FOLDER.to_owned() });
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
        let free = |title: &str| {
            session::unique(&dir, Video { title: title.into(), author: FOLDER.into() }).title
        };
        assert_eq!(free("call"), "call");
        std::fs::write(dir.join(FOLDER).join("call.md"), "").unwrap();
        std::fs::write(dir.join("transcripts").join(FOLDER).join("call (2).txt"), "").unwrap();
        std::fs::write(dir.join(FOLDER).join("call (3).mp4"), "").unwrap();
        assert_eq!(free("call"), "call (4)");
        let first = session::file_name(&free(&long));
        std::fs::write(dir.join(FOLDER).join(format!("{first}.md")), "").unwrap();
        assert_ne!(session::file_name(&free(&long)), first);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
