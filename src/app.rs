//! The running app: tray icon, global shortcuts, window, and the worker threads behind them.

use crate::audio::capture::{self, Cmd};
use crate::config::{self, Config, Hotkeys, Listen, Make, Settings, Style};
use crate::connect::notion::Notion;
use crate::connect::{keys, ollama, service};
use crate::connect::writer::{self, Writer};
use crate::connect::{self, credentials};
use crate::engine::Engine;
use crate::events::{Emit, Event, Line};
use crate::film::cut;
use crate::film::targets::{self, Target};
use crate::import;
use crate::library;
use crate::session::Segment;
use crate::study;
use crate::media::Video;
use crate::window::AppWindow;
use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Sender, bounded, unbounded};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::event::{Event as LoopEvent, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::platform::windows::WindowExtWindows;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CreateEventW, GetCurrentProcess, GetCurrentThread, INFINITE,
    NORMAL_PRIORITY_CLASS, SetEvent, SetPriorityClass, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

/// As many as fit across the page.
const LEVELS_KEPT: usize = 260;

/// Everything that can wake the main thread.
pub enum Signal {
    Worker(Event),
    /// A JSON request from the page.
    Request(String),
    /// The answer to one, worked out on another thread.
    Reply(Value),
    Hotkey(u32),
    Menu(String),
    Show,
    /// The page has played its closing animation, or did not answer in time.
    CloseWindow,
    /// The notes are written and the app may end.
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Idle,
    Recording,
    Paused,
    Quitting,
}

/// The phase after a command, or `None` if the command makes no sense right now.
fn next_phase(phase: Phase, cmd: Cmd) -> Option<Phase> {
    use Phase::*;
    match (phase, cmd) {
        (Quitting, _) => None,
        (_, Cmd::Quit) => Some(Quitting),
        (Idle | Paused, Cmd::Start(_)) => Some(Recording),
        (Recording, Cmd::Pause) => Some(Paused),
        (Recording | Paused, Cmd::Save | Cmd::Mark | Cmd::Microphone(_)) => Some(phase),
        (Recording | Paused, Cmd::Finish) => Some(Idle),
        _ => None,
    }
}

/// `config` is a settings file given on the command line. Each one is an app of its own.
pub fn run(settings: &Settings, config: Option<&Path>) -> Result<()> {
    let Some(show_requests) = claim_instance(config)? else { return Ok(()) };
    let web_data = match config {
        Some(file) => std::path::absolute(file)?.with_extension("window"),
        None => config::project_dirs()?.data_local_dir().join("window"),
    };
    work_in_background();

    let mut event_loop = EventLoopBuilder::<Signal>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let forward = {
        // The callbacks below must be shareable between threads, and a proxy is not.
        let proxy = Mutex::new(proxy.clone());
        Arc::new(move |signal| {
            // Fails only once the event loop is gone.
            let _ = proxy.lock().unwrap().send_event(signal);
        })
    };
    let f = forward.clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        if e.state == HotKeyState::Pressed {
            f(Signal::Hotkey(e.id));
        }
    }));
    let f = forward.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| f(Signal::Menu(e.id.0)))));
    let f = forward.clone();
    TrayIconEvent::set_event_handler(Some(move |e| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = e
        {
            f(Signal::Show);
        }
    }));
    let f = forward.clone();
    std::thread::Builder::new().name("instance".into()).spawn(move || {
        // SAFETY: the event handle stays open for the life of the process.
        while unsafe { WaitForSingleObject(show_requests as _, INFINITE) } == 0 {
            f(Signal::Show);
        }
    })?;

    let emit = |event| forward(Signal::Worker(event));
    if let Some(problem) = &settings.problem {
        tracing::error!("{problem}");
        emit(Event::Problem { text: "Some settings could not be read, so check them. See the log".into() });
    }
    std::thread::scope(|scope| -> Result<()> {
        let (tx, rx) = bounded(capture::CHANNEL_CAPACITY);
        let (cmds, cmd_rx) = bounded(16);
        let (exports, export_rx) = unbounded::<PathBuf>();
        scope.spawn(|| {
            let mut engine = Engine::new(settings, &emit);
            engine.keep_up = true;
            engine.run(rx);
            forward(Signal::Finished);
        });
        scope.spawn(|| {
            if let Err(e) = capture::run(cmd_rx, tx, settings, &emit) {
                tracing::error!("Recording stopped: {e:#}");
                emit(Event::Problem { text: format!("Recording stopped, restart the app: {e:#}") });
            }
        });
        let root = settings.get().output_dir.clone();
        scope.spawn(move || library::rescue(&root, capture::FILMING));
        // One at a time, so that two saves of a note cannot race each other.
        scope.spawn(|| {
            for note in export_rx {
                let note = match auto_study(&settings.get(), &note, &emit) {
                    Ok(note) => note,
                    Err(e) => {
                        tracing::error!("No language model can help: {e:#}");
                        let text = format!("The plain notes are saved, but the AI ones failed: {e:#}");
                        emit(Event::Problem { text });
                        note
                    }
                };
                if let Err(e) = auto_send(&settings.get(), &note) {
                    tracing::error!("Cannot send to Notion: {e:#}");
                    emit(Event::Problem { text: format!("Cannot send to Notion: {e:#}") });
                }
            }
        });

        let mut app = App::new(settings, cmds, exports, proxy, web_data)?;
        event_loop.run_return(|event, target, flow| {
            *flow = match app.handle(event, target) {
                Next::Wait => ControlFlow::Wait,
                Next::Exit => ControlFlow::Exit,
            };
        });
        // These take minutes, and nobody would see why the app cannot be started again meanwhile.
        // The plain notes are saved, and the better ones can be written from them later.
        if WRITING.try_lock().is_err() || import::is_running() {
            std::process::exit(0);
        }
        // Dropping `app` closes the command channels, which ends the threads.
        Ok(())
    })
}

/// Keeps the browser and video player ahead of transcription, whose threads belong to Whisper and
/// can only be slowed down along with the whole process. This thread answers clicks, so it is
/// lifted back up. The capture thread does the same for itself.
fn work_in_background() {
    // SAFETY: plain Win32 calls on the pseudo-handles of this process and thread.
    unsafe {
        SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// Makes this the only running copy. If one runs already, asks it to show its window.
fn claim_instance(config: Option<&Path>) -> Result<Option<usize>> {
    // Backslashes are not allowed in the name.
    let own = config.map(|c| c.display().to_string().replace(['\\', '/'], "."));
    let name = format!("LectureNexus.Show{}\0", own.unwrap_or_default());
    let name: Vec<u16> = name.encode_utf16().collect();
    // SAFETY: `name` is NUL-terminated and outlives the call. The handle stays open on purpose,
    // because it is what marks the app as running.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        if event.is_null() {
            bail!("Cannot start: {}", std::io::Error::last_os_error());
        }
        if exists {
            // Windows only lets the program the user just started bring a window forward.
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event);
            return Ok(None);
        }
        Ok(Some(event as usize))
    }
}

enum Next {
    Wait,
    Exit,
}

/// What the page shows about the current recording.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Live {
    phase: Phase,
    busy: bool,
    /// Seconds recorded, without pauses.
    elapsed: f64,
    video: Option<Video>,
    problem: Option<String>,
    /// What this session makes.
    make: Make,
    /// The size of the video so far.
    bytes: u64,
    /// Whether the microphone is heard, if this session has one.
    microphone: Option<bool>,
}

struct App<'a> {
    settings: &'a Settings,
    cmds: Sender<Cmd>,
    /// Finished notes on their way to a language model and Notion.
    exports: Sender<PathBuf>,
    proxy: EventLoopProxy<Signal>,
    web_data: PathBuf,
    data_dir: PathBuf,
    /// The notes folder, for the player in the window.
    library: Arc<Mutex<PathBuf>>,
    /// What the next video shows.
    target: Target,
    tray: Tray,
    shortcuts: Shortcuts,
    window: Option<AppWindow>,
    /// The closing animation is playing.
    closing: bool,
    live: Live,
    /// Lines of the current lecture, for a window that opens later.
    lines: Vec<Line>,
    /// The loudness shown in the window, how many there have been, and whether the window was
    /// hidden while some arrived.
    levels: VecDeque<f32>,
    levels_total: u64,
    levels_missed: bool,
    recorded: Duration,
    recording_since: Option<Instant>,
}

impl<'a> App<'a> {
    fn new(
        settings: &'a Settings,
        cmds: Sender<Cmd>,
        exports: Sender<PathBuf>,
        proxy: EventLoopProxy<Signal>,
        web_data: PathBuf,
    ) -> Result<Self> {
        let shortcuts = Shortcuts::new(&settings.get().hotkeys)?;
        Ok(Self {
            settings,
            cmds,
            exports,
            web_data,
            // Opens the window as soon as the event loop runs.
            data_dir: {
                let _ = proxy.send_event(Signal::Show);
                config::project_dirs()?.data_local_dir().to_owned()
            },
            proxy,
            library: Arc::new(Mutex::new(settings.get().output_dir.clone())),
            target: Target::default(),
            tray: Tray::new()?,
            shortcuts,
            window: None,
            closing: false,
            live: Live {
                phase: Phase::Idle,
                busy: false,
                elapsed: 0.0,
                video: None,
                problem: None,
                make: Make::Notes,
                bytes: 0,
                microphone: None,
            },
            lines: Vec::new(),
            levels: VecDeque::new(),
            levels_total: 0,
            levels_missed: false,
            recorded: Duration::ZERO,
            recording_since: None,
        })
    }

    fn handle(&mut self, event: LoopEvent<Signal>, target: &EventLoopWindowTarget<Signal>) -> Next {
        match event {
            // The recording goes on in the tray.
            LoopEvent::WindowEvent { event: WindowEvent::CloseRequested, .. } => self.close_window(),
            LoopEvent::UserEvent(signal) => match signal {
                Signal::Finished => return Next::Exit,
                Signal::Show => self.show(target),
                Signal::CloseWindow if self.closing => self.drop_window(),
                Signal::CloseWindow => {}
                Signal::Worker(event) => self.worker_event(event),
                Signal::Reply(reply) => self.send(&reply),
                Signal::Request(text) => self.request(&text),
                Signal::Hotkey(id) => {
                    if let Some(action) = self.shortcuts.action(id) {
                        self.act(action, "a shortcut");
                    }
                }
                Signal::Menu(id) if id == Tray::OPEN => self.show(target),
                Signal::Menu(id) => self.act(&id, "the tray menu"),
            },
            _ => {}
        }
        Next::Wait
    }

    fn close_window(&mut self) {
        if self.closing || self.window.is_none() {
            return self.drop_window();
        }
        self.closing = true;
        self.send(&json!({ "type": "closing" }));
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            let _ = proxy.send_event(Signal::CloseWindow);
        });
    }

    fn drop_window(&mut self) {
        self.window = None;
        self.closing = false;
    }

    fn show(&mut self, target: &EventLoopWindowTarget<Signal>) {
        if self.live.phase == Phase::Quitting {
            return;
        }
        if self.closing {
            self.drop_window();
        }
        if self.window.is_none() {
            match open_window(target, self.proxy.clone(), self.web_data.clone(), self.library.clone()) {
                Ok(window) => self.window = Some(window),
                // The tray and the shortcuts still work without a window.
                Err(e) => {
                    tracing::error!("{e:#}");
                    crate::error_box(&format!("{e:#}"));
                }
            }
        }
        if let Some(window) = &self.window {
            window.show();
        }
    }

    /// Runs a named action from the page, the tray menu or a shortcut.
    fn act(&mut self, action: &str, source: &str) {
        let recording = self.live.phase == Phase::Recording;
        let cmd = match action {
            "start" => Cmd::Start(self.target),
            "pause" => Cmd::Pause,
            "toggle" if recording => Cmd::Pause,
            "toggle" => Cmd::Start(self.target),
            "mark" if self.live.make.notes() => Cmd::Mark,
            "microphone" => match self.live.microphone {
                Some(on) => Cmd::Microphone(!on),
                None => return,
            },
            "save" => Cmd::Save,
            // The shortcut ends a lecture that is already paused.
            "export" if self.live.phase == Phase::Paused => Cmd::Finish,
            "export" => Cmd::Save,
            "finish" => Cmd::Finish,
            "mark" => return,
            "quit" => Cmd::Quit,
            _ => return tracing::warn!("Unknown action {action}"),
        };
        let Some(next) = next_phase(self.live.phase, cmd) else { return };
        tracing::info!("{cmd:?}, asked by {source}");
        if cmd == Cmd::Quit {
            QUITTING.store(true, Ordering::Relaxed);
        }
        if self.cmds.try_send(cmd).is_err() {
            self.live.problem = Some("The recorder does not answer. Restart the app.".into());
            if cmd != Cmd::Quit {
                return self.refresh();
            }
            // Nothing is left that could report back.
            let _ = self.proxy.send_event(Signal::Finished);
        }
        if cmd == Cmd::Mark {
            // The page and the shortcut show that it worked.
            return self.send(&json!({ "type": "marked" }));
        }
        if let Cmd::Microphone(on) = cmd {
            self.live.microphone = Some(on);
            return self.refresh();
        }
        if matches!(cmd, Cmd::Start(_)) && self.live.phase == Phase::Idle {
            let cfg = self.settings.get();
            self.live.make = cfg.make;
            self.live.bytes = 0;
            self.live.microphone = (cfg.listen != Listen::Pc).then_some(true);
            self.lines.clear();
            self.levels.clear();
            self.recorded = Duration::ZERO;
            self.live.video = None;
            self.live.problem = None;
            self.send(&json!({ "type": "begin", "silent": true }));
        }
        if let Some(since) = self.recording_since.take() {
            self.recorded += since.elapsed();
        }
        if next == Phase::Recording {
            self.recording_since = Some(Instant::now());
        }
        self.live.phase = next;
        if next == Phase::Quitting {
            self.window = None;
        }
        self.refresh();
    }

    fn worker_event(&mut self, event: Event) {
        match &event {
            Event::Levels { values } => {
                self.levels.extend(values);
                self.levels_total += values.len() as u64;
                let extra = self.levels.len().saturating_sub(LEVELS_KEPT);
                self.levels.drain(..extra);
                let hidden = self.window.as_ref().is_none_or(|w| w.window.is_minimized());
                if hidden || self.levels_missed {
                    // Whatever the page missed is sent in one piece when it is visible again.
                    self.levels_missed = hidden;
                    if !hidden {
                        self.send_all_levels();
                    }
                    return;
                }
                let message = json!({ "type": "levels", "values": values, "total": self.levels_total });
                return self.send(&message);
            }
            Event::PlaybackStarted => {
                if self.live.phase == Phase::Idle {
                    self.act("start", "a video that started");
                }
                return;
            }
            Event::Filming { bytes } => {
                self.live.bytes = *bytes;
                return self.refresh();
            }
            Event::VideoEnded { text, stop } => {
                if *stop {
                    self.act("finish", "the end of the video");
                }
                self.live.problem = Some(text.clone());
                return self.refresh();
            }
            Event::PlaybackEnded => return self.act("finish", "the video that ended"),
            Event::Busy { busy } => {
                self.live.busy = *busy;
                return self.refresh();
            }
            Event::Problem { text } => {
                self.live.problem = Some(text.clone());
                return self.refresh();
            }
            Event::Recovered => {
                self.live.problem = None;
                return self.refresh();
            }
            Event::Video { video } => {
                self.lines.clear();
                self.live.video = Some(video.clone());
                self.send(&json!({ "type": "begin" }));
                return self.refresh();
            }
            Event::Downloading { .. } | Event::Tested { .. } | Event::Importing { .. } => {}
            Event::Studying { path, on, percent } => {
                let path = relative(&self.settings.get().output_dir, path);
                return self.send(
                    &json!({ "type": "studying", "path": path, "on": on, "percent": percent }),
                );
            }
            Event::Lines { lines } => self.lines.extend(lines.iter().cloned()),
            Event::Saved { path, finished } => {
                let cfg = self.settings.get();
                let is_note = !library::is_video(path);
                if is_note
                    && !cfg.folder.path.as_os_str().is_empty()
                    && let Err(e) = connect::copy_to_folder(&cfg.folder.path, &cfg.output_dir, path)
                {
                    tracing::error!("Cannot copy the note: {e:#}");
                    self.live.problem = Some(format!("Cannot copy the note: {e:#}"));
                    self.refresh();
                }
                if *finished && is_note {
                    let _ = self.exports.send(path.clone());
                }
                let path = relative(&cfg.output_dir, path);
                return self
                    .send(&json!({ "type": "saved", "path": path, "finished": finished }));
            }
        }
        self.send(&serde_json::to_value(&event).unwrap_or_default());
    }

    fn send_all_levels(&self) {
        let message = json!({ "type": "levels", "values": self.levels, "total": self.levels_total });
        self.send(&message);
    }

    /// Shows the current state in the tray and the window.
    fn refresh(&mut self) {
        let running = self.recording_since.map(|s| s.elapsed()).unwrap_or_default();
        self.live.elapsed = (self.recorded + running).as_secs_f64();
        self.tray.update(&self.live);
        self.stay_out_of_the_picture();
        self.send(&json!({ "type": "live", "live": self.live }));
    }

    /// A video of the screen does not show this window. Windows are recorded one by one, so there
    /// it does not matter.
    fn stay_out_of_the_picture(&self) {
        let Some(window) = &self.window else { return };
        let filming = self.live.phase != Phase::Idle && self.live.make.video();
        let hide = filming && matches!(self.target, Target::Screen(_));
        // SAFETY: plain Win32 call on a window of this thread.
        unsafe {
            let how = if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
            SetWindowDisplayAffinity(window.window.hwnd() as _, how);
        }
    }

    fn send(&self, message: &Value) {
        if let Some(window) = &self.window {
            window.send(message);
        }
    }

    fn request(&mut self, text: &str) {
        let Ok(request) = serde_json::from_str::<Value>(text) else { return };
        let name = request["name"].as_str().unwrap_or_default().to_owned();
        let mut args = request["args"].clone();
        let id = request["id"].clone();
        let answer = match name.as_str() {
            "act" => {
                self.act(args["action"].as_str().unwrap_or_default(), "the window");
                Ok(Value::Null)
            }
            "ready" => {
                self.send(&json!({ "type": "begin" }));
                // A finished recording is found under Notes, not on the page for the next one.
                if self.live.phase != Phase::Idle || self.live.busy {
                    self.send(&json!({ "type": "lines", "lines": self.lines }));
                }
                self.send_all_levels();
                self.refresh();
                self.describe_settings()
            }
            "closed" => {
                let _ = self.proxy.send_event(Signal::CloseWindow);
                return;
            }
            "dismiss" => {
                self.live.problem = None;
                self.refresh();
                Ok(Value::Null)
            }
            "settings" => self.change_settings(args),
            "choose" => args["id"].as_str().unwrap_or_default().parse().map(|target| {
                self.target = target;
                Value::Null
            }),
            // Off while the user presses a new shortcut, or the old one would fire.
            "listenForShortcuts" => {
                let on = args["on"].as_bool().unwrap_or(true);
                let wanted = on.then(|| self.settings.get().hotkeys.clone());
                self.shortcuts.register(wanted.as_ref()).map(|()| Value::Null)
            }
            _ => {
                match name.as_str() {
                    "askLive" => args["lines"] = json!(self.lines),
                    "targets" => args["chosen"] = json!(self.target),
                    _ => {}
                }
                // Files, dialogs and the network can be slow, so they get their own thread.
                let (cfg, data) = (self.settings.get(), self.data_dir.clone());
                let proxy = self.proxy.clone();
                std::thread::spawn(move || {
                    let emit = |event| {
                        let _ = proxy.send_event(Signal::Worker(event));
                    };
                    let answer = answer(&name, &args, &cfg, &data, &emit);
                    let _ = proxy.send_event(Signal::Reply(reply(&id, answer)));
                });
                return;
            }
        };
        self.send(&reply(&id, answer));
    }

    fn change_settings(&mut self, patch: Value) -> Result<Value> {
        let patch: toml::Table = serde_json::from_value(patch)?;
        if let Some(keys) = patch.get("hotkeys").and_then(|k| k.as_table()) {
            for key in keys.values().filter_map(|k| k.as_str()) {
                parse_hotkey(key)?;
            }
        }
        let before = self.settings.get().hotkeys.clone();
        let cfg = self.settings.change(patch)?;
        *self.library.lock().unwrap() = cfg.output_dir.clone();
        if cfg.hotkeys != before {
            self.shortcuts.register(Some(&cfg.hotkeys))?;
        }
        self.describe_settings()
    }

    fn describe_settings(&self) -> Result<Value> {
        let cfg = self.settings.get();
        Ok(json!({
            "config": *cfg,
            "shortcutsTaken": self.shortcuts.taken,
            "shortcutsReplaced": self.shortcuts.replaced,
            "ollama": ollama::program().is_some(),
            "localModel": ollama::installed(&cfg.exam_notes.local_model),
            "offeredModel": ollama::MODEL,
            "services": keys::describe(),
            "canWrite": writer::is_available(&cfg.exam_notes),
            "notionConnected": credentials::read(credentials::NOTION)?.is_some(),
            "logFile": self.data_dir.join(crate::LOG),
            "version": env!("CARGO_PKG_VERSION"),
        }))
    }
}

/// Explorer silently opens the Documents folder when a path has a "/" in it.
fn windows_path(path: &Path) -> String {
    path.display().to_string().replace('/', "\\")
}

/// Windows gives new processes the priority of their parent, and the page must not be slow.
fn open_window(
    target: &EventLoopWindowTarget<Signal>,
    proxy: EventLoopProxy<Signal>,
    web_data: PathBuf,
    library: Arc<Mutex<PathBuf>>,
) -> Result<AppWindow> {
    // SAFETY: plain Win32 call on the pseudo-handle of this process.
    unsafe { SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS) };
    let window = AppWindow::open(target, proxy, web_data, library);
    work_in_background();
    window
}

fn reply(id: &Value, answer: Result<Value>) -> Value {
    match answer {
        Ok(value) => json!({ "type": "reply", "id": id, "value": value }),
        Err(e) => {
            tracing::warn!("Request failed: {e:#}");
            json!({ "type": "reply", "id": id, "error": format!("{e:#}") })
        }
    }
}

/// Answers requests that do not touch the app's own state.
fn answer(name: &str, args: &Value, cfg: &Config, data_dir: &Path, emit: &Emit) -> Result<Value> {
    let text = |key: &str| args[key].as_str().unwrap_or_default();
    let note = || library::resolve(&cfg.output_dir, text("path"));
    Ok(match name {
        "notes" => json!(library::list(&cfg.output_dir, text("query"))),
        // The screens and windows, and which one is recorded: the screen if the chosen one is gone.
        "targets" => {
            let all = targets::list();
            let chosen = text("chosen").parse().unwrap_or_default();
            let chosen = if all.iter().any(|c| c.id == chosen) { chosen } else { Target::default() };
            json!({ "all": all, "chosen": chosen })
        }
        "note" if library::is_video(&note()?) => {
            json!({ "text": "", "video": note()?.is_file().then(|| text("path")) })
        }
        "note" => json!({
            "text": std::fs::read_to_string(note()?).context("Cannot open this note")?,
            "video": library::video_of(&note()?).map(|v| relative(&cfg.output_dir, &v)),
            "notionLink": Notion::link(data_dir, text("path")),
            "edited": library::is_edited(&cfg.output_dir, &note()?),
        }),
        "saveNote" => {
            library::save_edited(&note()?, text("base"), text("text"))?;
            Value::Null
        }
        "rewriteNote" => {
            let ratio = args["ratio"].as_f64().context("How much to keep is missing")?;
            let cfg = Config { summary_ratio: ratio.clamp(0.05, 1.0) as f32, ..cfg.clone() };
            library::rewrite(&cfg, &note()?)?;
            Value::Null
        }
        "moveNote" => {
            let to = library::relocate(&cfg.output_dir, &note()?, text("folder"), text("name"))?;
            json!(relative(&cfg.output_dir, &to))
        }
        "deleteNote" => {
            library::recycle(&cfg.output_dir, &note()?)?;
            Value::Null
        }
        "openNote" => {
            let path = note()?;
            path.metadata().context("This is gone")?;
            Command::new("explorer").arg(windows_path(&path)).spawn()?;
            Value::Null
        }
        "revealNote" => {
            let select = format!("/select,\"{}\"", windows_path(&note()?));
            Command::new("explorer").raw_arg(select).spawn()?;
            Value::Null
        }
        "openFolder" => {
            std::fs::create_dir_all(&cfg.output_dir)?;
            Command::new("explorer").arg(windows_path(&cfg.output_dir)).spawn()?;
            Value::Null
        }
        "openNotion" => {
            let link = Notion::link(data_dir, text("path")).context("Not in Notion yet")?;
            if !link.starts_with("https://") {
                bail!("Not a web link: {link}");
            }
            Command::new("explorer").arg(link).spawn()?;
            Value::Null
        }
        "pickFolder" => json!(rfd::FileDialog::new().pick_folder()),
        "pickModel" => json!(
            rfd::FileDialog::new().add_filter("Whisper model", &["bin"]).pick_file()
        ),
        "log" => json!(read_end(&data_dir.join(crate::LOG), 200_000)?),
        "addKeys" => {
            keys::add(text("keys"), text("service"), text("url"), text("model"), &cfg.exam_notes, emit)?
        }
        "testKeys" => keys::test(text("service"), &cfg.exam_notes)?,
        "removeKey" => {
            let place = args["place"].as_u64().map(|n| n as usize);
            keys::remove(text("service"), place, text("key"))?;
            Value::Null
        }
        "listModels" => keys::models(text("service"), &cfg.exam_notes)?,
        "tryModel" => keys::try_model(text("service"), text("model"), &cfg.exam_notes, emit)?,
        "openOllamaPage" => {
            Command::new("explorer").arg("https://ollama.com/download/windows").spawn()?;
            Value::Null
        }
        "openKeysPage" => {
            let page = service::find(text("service"))?.keys_page;
            Command::new("explorer").arg(page).spawn()?;
            Value::Null
        }
        "askNote" => {
            let writer = Writer::connect(&cfg.exam_notes)?;
            library::ask(cfg, &writer, &note()?, text("question"))?
        }
        "askAll" => library::ask_all(cfg, &Writer::connect(&cfg.exam_notes)?, text("question"))?,
        "askLive" => ask_live(cfg, args)?,
        "rework" => {
            let writer = Writer::connect(&cfg.exam_notes)?;
            library::rework(cfg, &writer, &note()?, text("tool"), text("wish"))?
        }
        "quiz" => library::quiz(cfg, &Writer::connect(&cfg.exam_notes)?, &note()?)?,
        "addNote" => {
            json!(relative(&cfg.output_dir, &library::add(&note()?, text("title"), text("text"))?))
        }
        "makeNotes" => {
            import::run(cfg, &[note()?], emit)?;
            Value::Null
        }
        "cutVideo" => cut_video(&note()?, args)?,
        "exportNote" => export_note(cfg, &note()?, text("form"))?,
        "importFiles" => import_files(cfg, emit)?,
        "stopImport" => {
            import::stop();
            Value::Null
        }
        "downloadModel" => {
            ollama::download(|percent| emit(Event::Downloading { percent }))?;
            Value::Null
        }
        "studyNote" => {
            let style: Option<Style> = serde_json::from_value(args["style"].clone()).unwrap_or(None);
            json!(relative(&cfg.output_dir, &write_with_model(cfg, &note()?, style, emit)?))
        }
        "notionConnect" => {
            // An empty token means: keep the one that is already stored.
            let token = match text("token").trim() {
                "" => credentials::read(credentials::NOTION)?.context("Paste the token first")?,
                token => token.to_owned(),
            };
            Notion::new(token.clone(), text("parent"), data_dir)?.check()?;
            credentials::write(credentials::NOTION, &token)?;
            Value::Null
        }
        "notionDisconnect" => {
            credentials::delete(credentials::NOTION)?;
            Value::Null
        }
        "notionSend" => json!(send_to_notion(cfg, data_dir, &note()?)?),
        _ => return Err(anyhow!("Unknown request {name}")),
    })
}

/// Free keys only allow a few requests at a time, and this PC can run one model.
static WRITING: Mutex<()> = Mutex::new(());
/// The user wants to quit.
static QUITTING: AtomicBool = AtomicBool::new(false);

fn write_with_model(
    cfg: &Config,
    note: &Path,
    style: Option<Style>,
    emit: &Emit,
) -> Result<PathBuf> {
    let _one_at_a_time = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let tell = |on, percent| emit(Event::Studying { path: note.to_owned(), on, percent });
    tell(true, 0);
    let started = Instant::now();
    let progress = |done: usize, parts: usize| tell(true, done * 100 / parts.max(1));
    let written = Writer::connect(&cfg.exam_notes)
        .and_then(|writer| library::write_with_model(cfg, &writer, note, style, &progress));
    if let Ok(path) = &written {
        tracing::info!("Wrote AI notes in {:.0?}: {}", started.elapsed(), path.display());
        emit(Event::Saved { path: path.clone(), finished: false });
    }
    tell(false, 100);
    written
}

/// Lets the user pick recordings and turns them into notes, which then go the usual way. Returns
/// how many were picked.
fn import_files(cfg: &Config, emit: &Emit) -> Result<Value> {
    let files = rfd::FileDialog::new()
        .add_filter("Audio and video", crate::audio::file::EXTENSIONS)
        .set_title("Choose recordings to turn into notes")
        .pick_files()
        .unwrap_or_default();
    import::run(cfg, &files, emit)?;
    Ok(json!(files.len()))
}

/// Answers a question about what has been said so far.
fn ask_live(cfg: &Config, args: &Value) -> Result<Value> {
    let segments: Vec<Segment> = args["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| {
            let start = l["start"].as_f64()?;
            Some(Segment { start, end: start, text: l["text"].as_str()?.to_owned() })
        })
        .collect();
    if segments.is_empty() {
        bail!("Nothing has been written down yet, wait for the first lines");
    }
    let question = args["question"].as_str().unwrap_or_default();
    study::answer(&Writer::connect(&cfg.exam_notes)?, "This is still going on.", &segments, question)
}

/// Saves a part of a video, or its sound, where the user wants it. Returns the place, if any.
fn cut_video(video: &Path, args: &Value) -> Result<Value> {
    let time = |key: &str, other: f64| args[key].as_f64().unwrap_or(other);
    let picture = args["picture"].as_bool().unwrap_or(true);
    let (kind, ending, what) = if picture { ("Video", "mp4", "clip") } else { ("Sound", "m4a", "sound") };
    let name = video.file_stem().unwrap_or_default().to_string_lossy();
    let place = rfd::FileDialog::new()
        .add_filter(kind, &[ending])
        .set_file_name(format!("{name} ({what}).{ending}"))
        .save_file();
    if let Some(place) = &place {
        if place == video {
            bail!("Choose another name, this is the video itself");
        }
        cut::cut(video, place, time("from", 0.0), time("to", f64::MAX), picture)?;
    }
    Ok(json!(place))
}

/// Saves a copy of a note in another form, where the user wants it. Returns the place, if any.
fn export_note(cfg: &Config, note: &Path, form: &str) -> Result<Value> {
    let content = library::export(&cfg.output_dir, note, form)?;
    let (kind, ending) = match form {
        "cards" => ("Flashcards", "csv"),
        "srt" => ("Subtitles", "srt"),
        _ => ("Markdown", "md"),
    };
    let name = note.file_stem().unwrap_or_default().to_string_lossy();
    let place = rfd::FileDialog::new()
        .add_filter(kind, &[ending])
        .set_file_name(format!("{name}.{ending}"))
        .save_file();
    if let Some(place) = &place {
        std::fs::write(place, content)
            .with_context(|| format!("Cannot write {}", place.display()))?;
    }
    Ok(json!(place))
}

/// Has a finished note written by a language model if that is set up. Returns the note to go on with.
fn auto_study(cfg: &Config, note: &Path, emit: &Emit) -> Result<PathBuf> {
    let wanted = cfg.exam_notes.auto_write && !QUITTING.load(Ordering::Relaxed);
    if !wanted || !writer::is_available(&cfg.exam_notes) {
        return Ok(note.to_owned());
    }
    write_with_model(cfg, note, None, emit)
}

fn auto_send(cfg: &Config, note: &Path) -> Result<()> {
    let ready = cfg.notion.auto_send && !cfg.notion.parent.is_empty();
    if ready && credentials::read(credentials::NOTION)?.is_some() {
        send_to_notion(cfg, config::project_dirs()?.data_local_dir(), note)?;
    }
    Ok(())
}

fn send_to_notion(cfg: &Config, data_dir: &Path, note: &Path) -> Result<String> {
    // Manual and automatic sends share one list of pages.
    static SENDING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = SENDING.lock().unwrap_or_else(|e| e.into_inner());
    let token = credentials::read(credentials::NOTION)?.context("Notion is not connected yet")?;
    let markdown = std::fs::read_to_string(note).context("Cannot open this note")?;
    let link = Notion::new(token, &cfg.notion.parent, data_dir)?
        .send(&relative(&cfg.output_dir, note), &markdown)?;
    tracing::info!("Sent {} to Notion", note.display());
    Ok(link)
}

/// A note's path as the page knows it: "Channel/Video.md".
fn relative(root: &Path, note: &Path) -> String {
    note.strip_prefix(root).unwrap_or(note).to_string_lossy().replace('\\', "/")
}

/// The last whole lines of a file, up to `max` bytes.
fn read_end(path: &Path, max: u64) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).context("Cannot open the log")?;
    let from = file.metadata()?.len().saturating_sub(max);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let whole = if from > 0 { text.split_once('\n').map_or("", |(_, rest)| rest) } else { &text };
    Ok(whole.to_owned())
}

struct Shortcuts {
    manager: GlobalHotKeyManager,
    active: Vec<(HotKey, &'static str)>,
    /// Shortcuts that another program holds.
    taken: Vec<String>,
    /// For those that are taken, what works in their place.
    replaced: BTreeMap<String, String>,
}

impl Shortcuts {
    fn new(keys: &Hotkeys) -> Result<Self> {
        let mut shortcuts = Self {
            manager: GlobalHotKeyManager::new()?,
            active: Vec::new(),
            taken: Vec::new(),
            replaced: BTreeMap::new(),
        };
        shortcuts.register(Some(keys))?;
        Ok(shortcuts)
    }

    /// Replaces the registered shortcuts. `None` turns them all off.
    fn register(&mut self, keys: Option<&Hotkeys>) -> Result<()> {
        for (key, _) in self.active.drain(..) {
            self.manager.unregister(key)?;
        }
        let Some(keys) = keys else { return Ok(()) };
        self.taken.clear();
        self.replaced.clear();
        for (text, action) in
            [(&keys.start, "start"), (&keys.pause, "pause"), (&keys.export, "export"), (&keys.mark, "mark")]
        {
            let register =
                |text: &str| -> Result<HotKey> {
                    let key = parse_hotkey(text)?;
                    self.manager.register(key)?;
                    Ok(key)
                };
            if let Ok(key) = register(text) {
                self.active.push((key, action));
                continue;
            }
            // Two programs cannot share a shortcut, and most people would not know what to do.
            let letter = text.rsplit('+').next().unwrap_or_default();
            let others = ["Ctrl+Alt+Shift+", "Ctrl+Shift+Super+"].map(|m| format!("{m}{letter}"));
            match others.into_iter().find_map(|other| Some((register(&other).ok()?, other))) {
                Some((key, other)) => {
                    tracing::info!("Another program uses {text}, so {other} does the same");
                    self.active.push((key, action));
                    self.replaced.insert(text.clone(), other);
                }
                None => {
                    tracing::warn!("Another program uses {text}, choose others under Settings");
                    self.taken.push(text.clone());
                }
            }
        }
        Ok(())
    }

    fn action(&self, id: u32) -> Option<&'static str> {
        self.active.iter().find(|(key, _)| key.id() == id).map(|(_, action)| *action)
    }
}

fn parse_hotkey(text: &str) -> Result<HotKey> {
    text.parse().with_context(|| format!("\"{text}\" is not a shortcut"))
}

struct Tray {
    icon: TrayIcon,
    toggle: MenuItem,
    finish: MenuItem,
    shown: Option<(Phase, String)>,
}

impl Tray {
    const OPEN: &str = "open";

    fn new() -> Result<Self> {
        let toggle = MenuItem::with_id("toggle", "Start recording", true, None);
        let finish = MenuItem::with_id("finish", "Finish", false, None);
        let menu = Menu::with_items(&[
            &MenuItem::with_id(Self::OPEN, "Open LectureNexus", true, None),
            &PredefinedMenuItem::separator(),
            &toggle,
            &finish,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Quit", true, None),
        ])?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_icon(Icon::from_resource(1, None)?)
            .with_tooltip("LectureNexus")
            .build()?;
        Ok(Self { icon, toggle, finish, shown: None })
    }

    fn update(&mut self, live: &Live) {
        let state = match live.phase {
            Phase::Idle if live.busy => "Writing notes",
            Phase::Idle => "Ready",
            Phase::Recording => "Recording",
            Phase::Paused => "Paused",
            Phase::Quitting => "Finishing the notes",
        };
        let tip = match (&live.problem, &live.video) {
            (Some(problem), _) => format!("LectureNexus: {problem}"),
            (None, Some(video)) => format!("{state}: {}", video.title),
            (None, None) => format!("LectureNexus: {state}"),
        };
        // Windows cuts tooltips off at 127 characters.
        let tip: String = tip.chars().take(120).collect();
        if self.shown.as_ref() == Some(&(live.phase, tip.clone())) {
            return;
        }
        let recording = live.phase == Phase::Recording;
        self.toggle.set_text(match live.phase {
            Phase::Recording => "Pause",
            Phase::Paused => "Resume",
            _ => "Start recording",
        });
        self.finish.set_enabled(matches!(live.phase, Phase::Recording | Phase::Paused));
        let updated = Icon::from_resource(if recording { 2 } else { 1 }, None)
            .map_err(anyhow::Error::from)
            .and_then(|icon| Ok(self.icon.set_icon(Some(icon))?))
            .and_then(|()| Ok(self.icon.set_tooltip(Some(&tip))?));
        if let Err(e) = updated {
            tracing::warn!("Cannot update the tray icon: {e:#}");
        }
        self.shown = Some((live.phase, tip));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_only_apply_where_they_make_sense() {
        use Phase::*;
        assert_eq!(next_phase(Idle, Cmd::Start(Target::default())), Some(Recording));
        assert_eq!(next_phase(Recording, Cmd::Start(Target::default())), None);
        assert_eq!(next_phase(Paused, Cmd::Finish), Some(Idle));
        assert_eq!(next_phase(Idle, Cmd::Finish), None);
        assert_eq!(next_phase(Idle, Cmd::Save), None);
        assert_eq!(next_phase(Quitting, Cmd::Start(Target::default())), None);
        assert_eq!(next_phase(Recording, Cmd::Quit), Some(Quitting));
    }

    #[test]
    fn default_shortcuts_are_valid() {
        let keys = Config::parse("").unwrap().hotkeys;
        for key in [&keys.start, &keys.pause, &keys.export] {
            assert!(parse_hotkey(key).is_ok(), "{key}");
        }
        assert!(parse_hotkey("Ctrl+Nope").is_err());
    }

    #[test]
    fn explorer_gets_backslashes_only() {
        let note = library::resolve(Path::new("C:/My Notes"), "CS Channel/Trees.md").unwrap();
        assert_eq!(windows_path(&note), r"C:\My Notes\CS Channel\Trees.md");
    }

    #[test]
    fn long_logs_are_cut_at_a_line() {
        let path = std::env::temp_dir().join(format!("lecturenexus-log-{}", std::process::id()));
        std::fs::write(&path, "first line\nsecond\nthird\n").unwrap();
        assert_eq!(read_end(&path, 1000).unwrap(), "first line\nsecond\nthird\n");
        assert_eq!(read_end(&path, 15).unwrap(), "second\nthird\n");
        std::fs::remove_file(path).unwrap();
    }
}
