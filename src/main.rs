#![windows_subsystem = "windows"]

mod app;
mod audio;
mod config;
mod connect;
mod engine;
mod events;
mod library;
mod media;
mod nlp;
mod session;
mod study;
mod window;

use anyhow::{Context, Result, anyhow};
use audio::FrontEnd;
use audio::capture::{self, Cmd};
use clap::{Parser, Subcommand};
use config::Settings;
use crossbeam_channel::{Sender, bounded};
use engine::{Engine, Msg};
use events::{Emit, Event};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};

/// Offline lecture notes. Without a command, opens the app.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Settings file to use instead of the per-user config.toml.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Record system audio for a fixed time, without the window.
    Record {
        #[arg(long)]
        seconds: u64,
    },
    /// Turn a WAV file into notes.
    Wav { file: PathBuf },
    /// Rebuild notes from a saved transcript, for example after a crash.
    Notes { transcript: PathBuf },
    /// Have a language model write exam notes for a note in the notes folder.
    Exam { note: PathBuf },
}

fn main() {
    // A windowed exe has no console of its own. Borrow the terminal's, if there is one.
    // SAFETY: plain Win32 call without pointers.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    let cli = Cli::parse();
    let in_app = cli.command.is_none();
    if let Err(e) = run(cli) {
        tracing::error!("{e:#}");
        if in_app {
            error_box(&format!("{e:#}"));
        } else {
            eprintln!("Error: {e:#}");
        }
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    start_logging()?;
    let settings = Settings::load(cli.config.as_deref())?;
    match cli.command {
        None => app::run(&settings, cli.config.as_deref()),
        Some(Command::Record { seconds }) => print_saved(transcribe(&settings, |tx, emit| {
            let (cmds, cmd_rx) = bounded(2);
            std::thread::scope(|scope| {
                let producer = scope.spawn(|| capture::run(cmd_rx, tx, &settings, emit));
                cmds.send(Cmd::Start)?;
                std::thread::sleep(Duration::from_secs(seconds));
                cmds.send(Cmd::Quit)?;
                producer.join().map_err(|_| anyhow!("Recording crashed, see the log"))?
            })
        })?),
        Some(Command::Wav { file }) => {
            let silence_rms = settings.get().silence_rms;
            print_saved(transcribe(&settings, |tx, _| feed_wav(&file, tx, silence_rms))?)
        }
        Some(Command::Exam { note }) => {
            let cfg = settings.get();
            let writer = connect::writer::Writer::connect(&cfg.exam_notes)?;
            print_saved(Some(library::write_exam_notes(&cfg, &writer, &note)?))
        }
        Some(Command::Notes { transcript }) => {
            let saved = session::read_transcript(&transcript)?;
            let out = transcript.with_extension("md");
            nlp::exporter::save(&out, &library::render(&settings.get(), &saved)?)?;
            print_saved(Some(out))
        }
    }
}

/// Runs `feed` against a live transcriber and returns the notes file it wrote.
fn transcribe<F>(settings: &Settings, feed: F) -> Result<Option<PathBuf>>
where
    F: FnOnce(Sender<Msg>, &Emit) -> Result<()>,
{
    let emit = |event| {
        if let Event::Problem { text } = event {
            eprintln!("{text}");
        }
    };
    std::thread::scope(|scope| {
        let (tx, rx) = bounded(capture::CHANNEL_CAPACITY);
        let consumer = scope.spawn(|| Engine::new(settings, &emit).run(rx));
        let fed = feed(tx, &emit);
        let saved = consumer.join().map_err(|_| anyhow!("Transcription crashed, see the log"))?;
        fed.map(|()| saved)
    })
}

fn feed_wav(file: &Path, tx: Sender<Msg>, silence_rms: f32) -> Result<()> {
    let mut wav = hound::WavReader::open(file)
        .with_context(|| format!("Cannot read {}", file.display()))?;
    let spec = wav.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => wav.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
            wav.samples::<i32>().map(|s| s.map(|s| s as f32 * scale)).collect::<Result<_, _>>()?
        }
    };
    let mut front =
        FrontEnd::new(silence_rms, spec.sample_rate as usize, spec.channels as usize)?;
    let mut chunks = Vec::new();
    front.push(samples.into_iter(), &mut chunks)?;
    front.flush(&mut chunks);
    tx.send(Msg::Begin(chrono::Local::now()))?;
    for chunk in chunks {
        tx.send(Msg::Audio { chunk, video_time: None })?;
    }
    tx.send(Msg::Quit)?;
    Ok(())
}

fn print_saved(path: Option<PathBuf>) -> Result<()> {
    let path = path.context("No speech was found, so no notes were written")?;
    println!("Saved {}", path.display());
    Ok(())
}

pub const LOG: &str = "lecturenexus.log";

fn start_logging() -> Result<()> {
    const MAX_LOG: u64 = 5_000_000;
    let dir = config::project_dirs()?.data_local_dir().to_owned();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(LOG);
    if path.metadata().is_ok_and(|m| m.len() > MAX_LOG) {
        std::fs::rename(&path, dir.join("lecturenexus.old.log"))?;
    }
    let file = std::fs::OpenOptions::new().append(true).create(true).open(&path)?;
    tracing_subscriber::fmt()
        .with_writer(Mutex::new(file))
        .with_ansi(false)
        .with_target(false)
        .init();
    std::panic::set_hook(Box::new(|info| tracing::error!("{info}")));
    Ok(())
}

fn error_box(text: &str) {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("LectureNexus"));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_ICONERROR) };
}
