#![windows_subsystem = "windows"]

mod app;
mod audio;
mod config;
mod connect;
mod engine;
mod events;
mod film;
mod import;
mod library;
mod media;
mod nlp;
mod session;
mod study;
mod window;

use anyhow::{Context, Result, anyhow, bail};
use audio::capture::{self, Cmd};
use clap::{Parser, Subcommand};
use config::Settings;
use crossbeam_channel::{Sender, bounded};
use engine::{Engine, Msg};
use events::{Emit, Event};
use film::targets::{self, Target};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};

/// Notes from lectures and meetings. Without a command, opens the app.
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
    /// Record for a fixed time, without the app's window.
    Record {
        #[arg(long)]
        seconds: u64,
        /// If the settings ask for a video: the window with this in its title, not the screen.
        #[arg(long)]
        window: Option<String>,
    },
    /// Turn an audio or video file into notes.
    #[command(alias = "wav")]
    File { file: PathBuf },
    /// Rebuild notes from a saved transcript, for example after a crash.
    Notes { transcript: PathBuf },
    /// Have a language model write better notes for a note in the notes folder.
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
    // The window shows the problem and goes on. A command must not write to an unexpected folder.
    if let (Some(problem), Some(_)) = (&settings.problem, &cli.command) {
        bail!("{problem}");
    }
    match cli.command {
        None => app::run(&settings, cli.config.as_deref()),
        Some(Command::Record { seconds, window }) => print_saved(transcribe(&settings, |tx, emit| {
            let target = match window {
                Some(title) => {
                    let found = targets::list().into_iter().find(|c| c.name.contains(&title));
                    found.with_context(|| format!("No window is called {title}"))?.id
                }
                None => Target::default(),
            };
            let (cmds, cmd_rx) = bounded(2);
            std::thread::scope(|scope| {
                let producer = scope.spawn(|| capture::run(cmd_rx, tx, &settings, emit));
                cmds.send(Cmd::Start(target))?;
                std::thread::sleep(Duration::from_secs(seconds));
                cmds.send(Cmd::Quit)?;
                producer.join().map_err(|_| anyhow!("Recording crashed, see the log"))?
            })
        })?),
        Some(Command::File { file }) => {
            print_saved(transcribe(&settings, |tx, _| import::feed(&file, &settings.get(), &tx, &|_| {}))?)
        }
        Some(Command::Exam { note }) => {
            let cfg = settings.get();
            let writer = connect::writer::Writer::connect(&cfg.exam_notes)?;
            let note = std::path::absolute(note)?;
            let written = library::write_with_model(&cfg, &writer, &note, None, &|_, _| {});
            print_saved(Some(written?))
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
