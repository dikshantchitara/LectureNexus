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
use crate::film::tabs;
use crate::film::targets::{self, Target};
use crate::documents;
use crate::import;
use crate::install;
use crate::update;
use crate::library;
use crate::session::Segment;
use crate::study;
use crate::media::Video;
use crate::notices::{Kind, Notices, Toaster};
use crate::window::AppWindow;
use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::event::{Event as LoopEvent, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::platform::windows::WindowExtWindows;
use tao::window::Fullscreen;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CreateEventW, GetCurrentProcess, GetCurrentThread, INFINITE,
    NORMAL_PRIORITY_CLASS, SetEvent, SetPriorityClass, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GetForegroundWindow, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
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
    /// A notification was clicked, perhaps about a note.
    Open(Option<String>),
    /// Another version was started and wants to take over.
    Leave,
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

/// `config` is a settings file given on the command line. Each one is an app of its own. `hidden` starts
/// without a window.
pub fn run(settings: &Settings, config: Option<&Path>, hidden: bool) -> Result<()> {
    let Some(instance) = claim_instance(config)? else { return Ok(()) };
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
        while unsafe { WaitForSingleObject(instance.show as _, INFINITE) } == 0 {
            f(Signal::Show);
        }
    })?;
    let f = forward.clone();
    std::thread::Builder::new().name("handover".into()).spawn(move || {
        // SAFETY: as above.
        while unsafe { WaitForSingleObject(instance.leave as _, INFINITE) } == 0 {
            f(Signal::Leave);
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
        let (exports, export_rx) = unbounded::<Task>();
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
        let report = &emit;
        scope.spawn(move || {
            let emit = report;
            let mut tried = Tried::default();
            let mut daily = Daily::default();
            loop {
                let note = match export_rx.recv_timeout(TRY_AGAIN) {
                    Ok(Task::Finished(note)) => note,
                    Ok(task) => {
                        if matches!(task, Task::Retry) {
                            tried = Tried::default();
                        }
                        daily.remind(settings, emit);
                        catch_up(settings, &export_rx, &mut tried, emit);
                        continue;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        daily.remind(settings, emit);
                        // What failed gets a few more chances, the service may be back.
                        if tried.rounds < 3 {
                            tried = Tried { rounds: tried.rounds + 1, ..Tried::default() };
                        }
                        catch_up(settings, &export_rx, &mut tried, emit);
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                let note = match auto_study(&settings.get(), &note, emit) {
                    Ok(note) => note,
                    Err(e) => {
                        tracing::error!("No language model can help: {e:#}");
                        let text = format!("The plain notes are saved, but the AI ones failed: {e:#}");
                        emit(Event::Problem { text });
                        tried.jobs.insert((note.clone(), library::NOTES));
                        note
                    }
                };
                if let Err(e) = auto_send(&settings.get(), &note) {
                    tracing::error!("Cannot send to Notion: {e:#}");
                    emit(Event::Problem { text: format!("Cannot send to Notion: {e:#}") });
                }
                catch_up(settings, &export_rx, &mut tried, emit);
            }
        });
        // Older recordings may miss something too.
        let _ = exports.send(Task::Look);

        let mut app = App::new(settings, cmds, exports, proxy, web_data)?;
        if !hidden {
            // Opens the window as soon as the event loop runs.
            let _ = app.proxy.send_event(Signal::Show);
        }
        app.welcome();
        // The version before this one needs a moment to end.
        std::thread::spawn(|| {
            std::thread::sleep(HANDOVER * 2);
            install::tidy_up();
        });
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

/// The events that other copies of the app wake this one with. They stay open on purpose, because
/// they mark it as running.
struct Instance {
    show: usize,
    leave: usize,
}

/// How long an older version may take to end.
const HANDOVER: Duration = Duration::from_secs(12);

/// Opens an event that all copies of the app know, and tells whether another one has it already.
/// `own` is empty, or belongs to a settings file.
fn open_event(what: &str, own: &str) -> Result<(usize, bool)> {
    let name: Vec<u16> = format!("LectureNexus.{what}{own}\0").encode_utf16().collect();
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let (event, exists) = unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        (event, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    if event.is_null() {
        bail!("Cannot start: {}", std::io::Error::last_os_error());
    }
    Ok((event as usize, exists))
}

/// Asks a running copy to end, and waits for it. Both events must be open. Returns a new "Show" event,
/// and whether the copy still runs.
fn send_away(leave: usize, mut show: usize, own: &str) -> Result<(usize, bool)> {
    let mut runs = true;
    // SAFETY: the event is open.
    unsafe { SetEvent(leave as _) };
    let start = Instant::now();
    while runs && start.elapsed() < HANDOVER {
        // SAFETY: `show` is open, and not used any more after this.
        unsafe { CloseHandle(show as _) };
        std::thread::sleep(Duration::from_millis(150));
        (show, runs) = open_event("Show", own)?;
    }
    Ok((show, runs))
}

/// Ends a running app, and returns false if it has something to finish first.
pub fn ask_to_leave() -> Result<bool> {
    let (show, runs) = open_event("Show", "")?;
    let (leave, _) = open_event("Leave", "")?;
    // They close when this process ends, which is soon.
    Ok(!runs || !send_away(leave, show, "")?.1)
}

/// Makes this the only running copy. The same version is asked to show its window if it runs
/// already, and another version to make room, so that an update does not open the old one.
fn claim_instance(config: Option<&Path>) -> Result<Option<Instance>> {
    // Backslashes are not allowed in the name.
    let own = config.map(|c| c.display().to_string().replace(['\\', '/'], ".")).unwrap_or_default();
    let open = |what: &str| open_event(what, &own);
    let version = concat!("Version.", env!("CARGO_PKG_VERSION"));
    let (same, is_same) = open(version)?;
    let (mut show, mut runs) = open("Show")?;
    // Versions before 0.4.0 do not listen for this.
    let (leave, listens) = open("Leave")?;
    if runs && !is_same && listens {
        tracing::info!("Asking another version to make room");
        (show, runs) = send_away(leave, show, &own)?;
    }
    if runs {
        // SAFETY: plain Win32 calls, the event is open. Windows only lets the program the user just
        // started bring a window forward.
        unsafe {
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(show as _);
        }
        if !is_same {
            crate::error_box(
                "Another version of LectureNexus is still running, and it may be recording. \
                 Right-click its icon near the clock, choose Quit, and open this one again.",
            );
        }
        return Ok(None);
    }
    // Stays open for the life of the process.
    let _ = same;
    Ok(Some(Instance { show, leave }))
}

/// Work for the thread that has notes written.
enum Task {
    /// A recording is finished.
    Finished(PathBuf),
    /// There may be time for what is missing.
    Look,
    /// The same, and what failed may work now, for example with a new key.
    Retry,
}

/// How long to wait before what failed is tried again.
const TRY_AGAIN: Duration = Duration::from_secs(15 * 60);
/// After this many failures in a row the service is given a rest.
const FAILURES: usize = 3;

/// What the user hears about once a day.
#[derive(Default)]
struct Daily {
    cards: Option<chrono::NaiveDate>,
    update: Option<chrono::NaiveDate>,
}

impl Daily {
    fn remind(&mut self, settings: &Settings, emit: &Emit) {
        let cfg = settings.get();
        // Nobody wants to hear about cards in the middle of a lecture.
        if RECORDING.load(Ordering::Relaxed) || QUITTING.load(Ordering::Relaxed) {
            return;
        }
        let now = chrono::Local::now();
        let today = Some(now.date_naive());
        if cfg.reminders && self.cards != today {
            let count = library::due_cards(&cfg.output_dir, now.timestamp());
            if count > 0 {
                self.cards = today;
                emit(Event::CardsDue { count });
            }
        }
        if cfg.updates && self.update != today {
            match update::check(&cfg.update_address) {
                Ok(found) => {
                    self.update = today;
                    if let Some(release) = found {
                        emit(Event::UpdateFound { version: release.version });
                    }
                }
                // Without the internet, it is tried again later the same day.
                Err(e) => tracing::warn!("Cannot look for updates: {e:#}"),
            }
        }
    }
}

/// What failed lately, so that it is not tried without end.
#[derive(Default)]
struct Tried {
    jobs: HashSet<(PathBuf, &'static str)>,
    rounds: usize,
}

/// Has everything written that recordings still miss: their notes, and the documents that are made
/// from them. Works one by one, and makes room as soon as a recording starts or is finished.
fn catch_up(settings: &Settings, tasks: &Receiver<Task>, tried: &mut Tried, emit: &Emit) {
    let mut failures = 0;
    loop {
        let cfg = settings.get();
        let wanted = cfg.exam_notes.auto_write && writer::is_available(&cfg.exam_notes);
        let stop = QUITTING.load(Ordering::Relaxed) || RECORDING.load(Ordering::Relaxed) || import::is_running();
        if !wanted || stop || !tasks.is_empty() || failures == FAILURES {
            break;
        }
        // Somebody is waiting for theirs.
        if ASKED.load(Ordering::Relaxed) > 0 {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let missing = library::missing(&cfg.output_dir);
        let is_new = |note: &Path, name| !tried.jobs.contains(&(note.to_owned(), name));
        let left = missing.iter().filter(|(note, names)| names.iter().any(|n| is_new(note, *n))).count();
        let next = missing.iter().find_map(|(note, names)| Some((note, *names.iter().find(|n| is_new(note, **n))?)));
        let Some((note, name)) = next else { break };
        let is_last = missing.iter().any(|(n, names)| n == note && names.iter().filter(|n| is_new(note, **n)).count() == 1);
        emit(Event::Waiting { left });
        let made = match name {
            library::NOTES => write_with_model(&cfg, note, None, emit).map(drop),
            _ => make_document(&cfg, note, name, "", emit).map(drop),
        };
        match made {
            Ok(()) => {
                failures = 0;
                // The documents are announced together.
                if name != library::NOTES && is_last {
                    emit(Event::Written { path: note.clone(), name: ALL.into() });
                }
            }
            Err(e) => {
                tracing::warn!("Cannot write {name} for {}: {e:#}", note.display());
                emit(Event::NotWritten { path: note.clone(), name: name.into(), text: format!("{e:#}"), asked: false });
                failures += 1;
                tried.jobs.insert((note.clone(), name));
            }
        }
    }
    emit(Event::Waiting { left: 0 });
}

/// The name for all documents that are written without being asked for.
const ALL: &str = "all";

/// What the names of the documents mean to the user.
fn document_name(name: &str) -> &str {
    match name {
        library::NOTES => "AI notes",
        ALL => "AI documents",
        "sheet" => "Cheat sheet",
        "simple" => "Simple explanation",
        "quiz" => "Quiz",
        "email" => "Follow-up email",
        "article" => "Article",
        "translate" => "Translation",
        _ => "Document",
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
    exports: Sender<Task>,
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
    /// Recordings that something is still written for.
    waiting: usize,
    notices: Notices,
    toaster: Toaster,
    /// What a model writes right now, as the message for the page, and since when.
    work: Option<(Value, Instant)>,
    /// The file that is being turned into notes, in the same way.
    importing: Option<Value>,
    /// What the page opens as soon as it can.
    wanted: Option<String>,
}

impl<'a> App<'a> {
    fn new(
        settings: &'a Settings,
        cmds: Sender<Cmd>,
        exports: Sender<Task>,
        proxy: EventLoopProxy<Signal>,
        web_data: PathBuf,
    ) -> Result<Self> {
        let shortcuts = Shortcuts::new(&settings.get().hotkeys)?;
        let clicks = Mutex::new(proxy.clone());
        let on_click = Arc::new(move |note| {
            let _ = clicks.lock().unwrap().send_event(Signal::Open(note));
        });
        Ok(Self {
            notices: Notices::load(web_data.with_extension("notices.json")),
            toaster: Toaster::new(config::project_dirs()?.data_local_dir(), on_click),
            work: None,
            importing: None,
            wanted: None,
            settings,
            cmds,
            exports,
            web_data,
            data_dir: config::project_dirs()?.data_local_dir().to_owned(),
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
            waiting: 0,
        })
    }

    /// Tells the user that the app runs, and what works while its window is closed.
    fn welcome(&mut self) {
        let start = self.shortcuts.keys("start");
        let text = match start {
            Some(keys) => format!("It stays near the clock. {keys} starts a recording at any time."),
            None => "It stays near the clock, also when its window is closed.".into(),
        };
        self.notify(Kind::Info, "LectureNexus is running", &text, None, true);
        let taken = self.shortcuts.taken.join(", ");
        if !taken.is_empty() {
            let text = format!("Another program uses {taken}. Choose other keys under Settings.");
            self.notify(Kind::Problem, "A shortcut does not work", &text, None, false);
        }
    }

    /// Keeps a notice for the panel. Windows shows it too if it is `loud`, or if nobody is looking
    /// at the window.
    fn notify(&mut self, kind: Kind, title: &str, text: &str, note: Option<String>, loud: bool) {
        if !self.notices.add(kind, title, text, note.clone()) {
            return;
        }
        self.send(&json!({ "type": "notices", "list": self.notices.list() }));
        self.toast(title, text, note, loud);
    }

    fn toast(&mut self, title: &str, text: &str, note: Option<String>, loud: bool) {
        // SAFETY: plain Win32 call.
        let front = unsafe { GetForegroundWindow() } as isize;
        let is_seen = self.window.as_ref().is_some_and(|w| w.window.hwnd() == front);
        // They would be part of a video of the screen.
        let on_film = self.live.phase == Phase::Recording
            && self.live.make.video()
            && matches!(self.target, Target::Screen(_));
        if self.settings.get().notifications && (loud || !(is_seen || on_film)) {
            // What the recorder does replaces what it did before.
            let tag = if loud { "recorder" } else { "" };
            self.toaster.show(title, text, tag, note);
        }
    }

    /// Opens a note on the page, now or when there is one.
    fn open_note(&mut self) {
        if let Some(path) = self.wanted.take() {
            self.send(&json!({ "type": "open", "path": path }));
        }
    }

    fn handle(&mut self, event: LoopEvent<Signal>, target: &EventLoopWindowTarget<Signal>) -> Next {
        match event {
            // The recording goes on in the tray.
            LoopEvent::WindowEvent { event: WindowEvent::CloseRequested, .. } => self.close_window(),
            LoopEvent::UserEvent(signal) => match signal {
                Signal::Finished => {
                    let text = "Nothing is recorded any more, and the shortcuts are off.";
                    self.notify(Kind::Info, "LectureNexus has stopped", text, None, true);
                    return Next::Exit;
                }
                Signal::Show => self.show(target),
                Signal::Open(note) => {
                    let is_open = self.window.is_some() && !self.closing;
                    self.wanted = note;
                    self.show(target);
                    // A new page says when it is ready.
                    if is_open {
                        self.open_note();
                    }
                }
                // A recording is never cut short for an update.
                Signal::Leave if self.live.phase == Phase::Idle && !import::is_running() => {
                    self.act("quit", "another version that was started");
                }
                Signal::Leave => {}
                Signal::CloseWindow if self.closing => self.drop_window(),
                Signal::CloseWindow => {}
                Signal::Worker(event) => self.worker_event(event),
                Signal::Reply(reply) => self.send(&reply),
                Signal::Request(text) => self.request(&text),
                Signal::Hotkey(id) => {
                    match self.shortcuts.action(id) {
                        Some("open") => self.show(target),
                        Some(action) => self.act(action, "a shortcut"),
                        None => {}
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
            std::thread::sleep(Duration::from_millis(3000));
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
        self.tell_recorder(cmd);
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
        if next == Phase::Recording {
            RECORDING.store(true, Ordering::Relaxed);
        }
        if next == Phase::Quitting {
            self.window = None;
        }
        self.refresh();
    }

    /// Says what the recorder does, for those who used a shortcut or the tray.
    fn tell_recorder(&mut self, cmd: Cmd) {
        let press = |keys: Option<&str>, what: &str| keys.map(|k| format!(" {k} {what}.")).unwrap_or_default();
        let (title, text) = match cmd {
            Cmd::Start(_) if self.live.phase == Phase::Paused => ("Recording goes on", String::new()),
            Cmd::Start(_) => {
                let what = match self.settings.get().make {
                    Make::Notes => "Notes are written while you listen.",
                    Make::Both => "The picture and the sound are recorded, and notes are written.",
                    Make::Video => "The picture and the sound are recorded.",
                };
                ("Recording started", what.to_owned() + &press(self.shortcuts.keys("pause"), "pauses it"))
            }
            Cmd::Pause => ("Recording paused", press(self.shortcuts.keys("start"), "goes on").trim().to_owned()),
            Cmd::Finish => ("Recording finished", "The last words are being written down.".into()),
            // These are only worth a word when the window cannot show them.
            Cmd::Mark => return self.toast("Moment marked", "It gets its own place in the notes.", None, false),
            Cmd::Save => return self.toast("Saving the notes", "The recording goes on.", None, false),
            _ => return,
        };
        self.notify(Kind::Info, title, &text, None, true);
    }

    /// The path for the page, and the name to show, of a note or video.
    fn name_of(&self, path: &Path) -> (String, String) {
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        (relative(&self.settings.get().output_dir, path), name)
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
                self.notify(Kind::Problem, "Please look at this", text, None, false);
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
            Event::Importing { name, .. } => {
                self.importing = (!name.is_empty()).then(|| serde_json::to_value(&event).unwrap_or_default());
            }
            Event::CardsDue { count } => {
                let title = "Cards to revise";
                if !self.notices.said_today(title) {
                    let text = match count {
                        1 => "One card that you learned is due again.".to_owned(),
                        n => format!("{n} cards that you learned are due again. A few minutes are enough."),
                    };
                    self.notify(Kind::Info, title, &text, Some("#revise".into()), true);
                }
                return;
            }
            Event::UpdateFound { version } => {
                let title = "A new version is ready";
                if !self.notices.said_today(title) {
                    let text = format!("LectureNexus {version} can be installed under Settings.");
                    self.notify(Kind::Info, title, &text, Some("#settings".into()), true);
                }
                return;
            }
            Event::Downloading { .. } | Event::Tested { .. } | Event::Updating { .. } => {}
            Event::Studying { path, on, done, steps } => {
                let (path, _) = self.name_of(path);
                let message = json!({ "type": "studying", "path": path, "on": on, "done": done, "steps": steps });
                self.work = on.then(|| (message.clone(), Instant::now()));
                return self.send(&message);
            }
            Event::Making { path, name, on } => {
                let (path, _) = self.name_of(path);
                let message = json!({ "type": "making", "path": path, "name": name, "on": on });
                self.work = on.then(|| (message.clone(), Instant::now()));
                return self.send(&message);
            }
            Event::Written { path, name } => {
                let (path, title) = self.name_of(path);
                let ready = if name == ALL { "are ready" } else if name == library::NOTES { "are written" } else { "is ready" };
                let text = format!("{} {ready}", document_name(name));
                return self.notify(Kind::Done, &text, &title, Some(path), false);
            }
            Event::NotWritten { path, name, text, asked } => {
                let (path, title) = self.name_of(path);
                let what = format!("Could not write: {}", document_name(name).to_lowercase());
                let text = format!("{title}. {text}");
                if *asked {
                    return self.notify(Kind::Problem, &what, &text, Some(path), false);
                }
                // It is tried again later, so the list is enough.
                self.notices.add(Kind::Problem, &what, &text, Some(path));
                return self.send(&json!({ "type": "notices", "list": self.notices.list() }));
            }
            Event::TooShort { path } => {
                let (path, title) = self.name_of(path);
                let text = format!("{title}. The plain notes are saved. AI notes need about {} words.", study::MIN_WORDS);
                self.notices.add(Kind::Info, "Too short for AI notes", &text, Some(path));
                return self.send(&json!({ "type": "notices", "list": self.notices.list() }));
            }
            Event::Waiting { left } => self.waiting = *left,
            // The next one may have started already.
            Event::Ended => {
                RECORDING.store(self.live.phase != Phase::Idle, Ordering::Relaxed);
                let _ = self.exports.send(Task::Look);
                return;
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
                if *finished {
                    let (link, title) = self.name_of(path);
                    let what = if is_note { "Notes saved" } else { "Video saved" };
                    self.notify(Kind::Done, what, &title, Some(link), false);
                }
                if *finished && is_note {
                    let _ = self.exports.send(Task::Finished(path.clone()));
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
                self.send(&json!({ "type": "notices", "list": self.notices.list() }));
                if let Some((work, since)) = &self.work {
                    let mut work = work.clone();
                    work["seconds"] = since.elapsed().as_secs_f64().into();
                    self.send(&work);
                }
                if let Some(importing) = &self.importing {
                    self.send(importing);
                }
                self.open_note();
                self.describe_settings()
            }
            "noticesSeen" => {
                self.notices.mark_seen();
                Ok(Value::Null)
            }
            "clearNotices" => {
                self.notices.clear();
                self.send(&json!({ "type": "notices", "list": [] }));
                Ok(Value::Null)
            }
            "fullscreen" => {
                let on = args["on"].as_bool().unwrap_or(false);
                if let Some(window) = &self.window {
                    window.window.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
                }
                Ok(Value::Null)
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
            "startAtSignIn" => {
                install::start_at_sign_in(args["on"].as_bool().unwrap_or(false)).and_then(|()| self.describe_settings())
            }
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
                    "choose" => self.target = args["id"].as_str().and_then(|id| id.parse().ok()).unwrap_or(self.target),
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
        let writing = patch.contains_key("exam_notes");
        let cfg = self.settings.change(patch)?;
        *self.library.lock().unwrap() = cfg.output_dir.clone();
        if writing {
            let _ = self.exports.send(Task::Retry);
        }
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
            "waiting": self.waiting,
            "canWrite": writer::is_available(&cfg.exam_notes),
            "notionConnected": credentials::read(credentials::NOTION)?.is_some(),
            "logFile": self.data_dir.join(crate::LOG),
            "version": env!("CARGO_PKG_VERSION"),
            "installed": install::is_installed(),
            "startsAtSignIn": install::starts_at_sign_in(),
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
        "tabs" => json!(tabs::hidden()),
        "choose" => {
            let target: Target = text("id").parse()?;
            target.open_up()?;
            if let Some(place) = args["place"].as_u64() {
                tabs::show(target, place as usize, text("name"))?;
            }
            Value::Null
        }
        "note" if library::is_video(&note()?) => {
            json!({ "text": "", "video": note()?.is_file().then(|| text("path")) })
        }
        "note" => json!({
            "text": std::fs::read_to_string(note()?).context("Cannot open this note")?,
            "video": library::video_of(&note()?).map(|v| relative(&cfg.output_dir, &v)),
            "notionLink": Notion::link(data_dir, text("path")),
            "edited": library::is_edited(&cfg.output_dir, &note()?),
            "documents": library::documents(&cfg.output_dir, &note()?),
            "voices": library::voices(&cfg.output_dir, &note()?),
            "original": library::original_of(&note()?).map(|o| documents::kind(&o)),
        }),
        // The shape of every page, so that the page knows its height before the pictures come.
        "pages" => json!(documents::shapes(&library::original_of(&note()?).context("The document is gone")?)?),
        "openOriginal" => {
            let original = library::original_of(&note()?).context("The document is gone")?;
            Command::new("explorer").arg(windows_path(&original)).spawn()?;
            Value::Null
        }
        "nameVoices" => {
            // What is being written now has the old names in memory.
            if RECORDING.load(Ordering::Relaxed) || import::is_running() {
                bail!("Wait until the recording is finished");
            }
            let names: Vec<(String, String)> = serde_json::from_value(args["names"].clone())?;
            library::name_voices(&cfg.output_dir, &note()?, &names)?;
            Value::Null
        }
        "install" => {
            install::install()?;
            Value::Null
        }
        "checkUpdate" => json!(update::check(&cfg.update_address)?),
        "installUpdate" => {
            let busy = || RECORDING.load(Ordering::Relaxed) || import::is_running();
            if busy() {
                bail!("Finish the recording first, because the app starts again");
            }
            let release = update::check(&cfg.update_address)?.context("This is the newest version")?;
            let fetched = update::fetch(&release, &data_dir.join("update"), &|percent| emit(Event::Updating { percent }))?;
            if busy() {
                bail!("A recording has started. Finish it first, then update again");
            }
            tracing::info!("Updating to {}", release.version);
            update::start(&fetched)?;
            Value::Null
        }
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
        "keep" => {
            library::keep(&cfg.output_dir, &note()?, text("name"), &args["value"])?;
            Value::Null
        }
        "cards" => json!(library::all_cards(&cfg.output_dir)),
        "rateCard" => {
            let known = args["known"].as_bool().unwrap_or(false);
            let now = chrono::Local::now().timestamp();
            json!(library::rate_card(&cfg.output_dir, &note()?, text("front"), known, now)?)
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
        "makeDocument" => {
            let writer = Writer::connect(&cfg.exam_notes)?;
            let made = library::make_document(cfg, &writer, &note()?, text("name"), text("wish"));
            tell_written(&note()?, text("name"), made.as_ref().err(), emit);
            made?
        }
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
            let written = write_with_model(cfg, &note()?, style, emit);
            if let Err(e) = &written {
                tell_written(&note()?, library::NOTES, Some(e), emit);
            }
            json!(relative(&cfg.output_dir, &written?))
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
/// From the start of a recording until its last words are written down. Nothing else may slow this
/// PC down, and its notes are not complete yet.
static RECORDING: AtomicBool = AtomicBool::new(false);
/// How many are waiting to have notes written. The background work lets them go first.
static ASKED: AtomicUsize = AtomicUsize::new(0);

fn tell_written(note: &Path, name: &str, error: Option<&anyhow::Error>, emit: &Emit) {
    let (path, name) = (note.to_owned(), name.to_owned());
    emit(match error {
        None => Event::Written { path, name },
        Some(e) => Event::NotWritten { path, name, text: format!("{e:#}"), asked: true },
    });
}

/// Makes a document from a note in the background.
fn make_document(cfg: &Config, note: &Path, name: &str, wish: &str, emit: &Emit) -> Result<Value> {
    let _one_at_a_time = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let tell = |on| emit(Event::Making { path: note.to_owned(), name: name.to_owned(), on });
    tell(true);
    let started = Instant::now();
    let made = Writer::connect(&cfg.exam_notes)
        .and_then(|writer| library::make_document(cfg, &writer, note, name, wish));
    if made.is_ok() {
        tracing::info!("Wrote {name} in {:.0?}: {}", started.elapsed(), note.display());
    }
    tell(false);
    made
}

fn write_with_model(
    cfg: &Config,
    note: &Path,
    style: Option<Style>,
    emit: &Emit,
) -> Result<PathBuf> {
    ASKED.fetch_add(1, Ordering::Relaxed);
    let _one_at_a_time = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    ASKED.fetch_sub(1, Ordering::Relaxed);
    let tell = |on, done, steps| emit(Event::Studying { path: note.to_owned(), on, done, steps });
    tell(true, 0, 1);
    let started = Instant::now();
    let progress = |done: usize, steps: usize| tell(true, done, steps);
    let written = Writer::connect(&cfg.exam_notes)
        .and_then(|writer| library::write_with_model(cfg, &writer, note, style, &progress));
    if let Ok(path) = &written {
        tracing::info!("Wrote AI notes in {:.0?}: {}", started.elapsed(), path.display());
        emit(Event::Saved { path: path.clone(), finished: false });
        tell_written(path, library::NOTES, None, emit);
    }
    tell(false, 1, 1);
    written
}

/// Lets the user pick recordings and documents and turns them into notes, which then go the usual way. Returns
/// how many were picked.
fn import_files(cfg: &Config, emit: &Emit) -> Result<Value> {
    let files = rfd::FileDialog::new()
        .add_filter("Recordings and documents", &[crate::audio::file::EXTENSIONS, documents::EXTENSIONS].concat())
        .add_filter("Documents", documents::EXTENSIONS)
        .add_filter("Audio and video", crate::audio::file::EXTENSIONS)
        .set_title("Choose files to turn into notes")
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
    if !library::is_long_enough(&cfg.output_dir, note) {
        emit(Event::TooShort { path: note.to_owned() });
        return Ok(note.to_owned());
    }
    // The next lecture may have begun already, and must not stutter.
    while writer::is_only_local(&cfg.exam_notes) && RECORDING.load(Ordering::Relaxed) {
        if QUITTING.load(Ordering::Relaxed) {
            return Ok(note.to_owned());
        }
        std::thread::sleep(Duration::from_secs(1));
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
    /// What is registered, what it does, and its keys to show.
    active: Vec<(HotKey, &'static str, String)>,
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
        for (key, ..) in self.active.drain(..) {
            self.manager.unregister(key)?;
        }
        let Some(keys) = keys else { return Ok(()) };
        self.taken.clear();
        self.replaced.clear();
        for (text, action) in
            [(&keys.start, "start"), (&keys.pause, "pause"), (&keys.export, "export"), (&keys.mark, "mark"), (&keys.open, "open")]
        {
            let register =
                |text: &str| -> Result<HotKey> {
                    let key = parse_hotkey(text)?;
                    self.manager.register(key)?;
                    Ok(key)
                };
            if let Ok(key) = register(text) {
                self.active.push((key, action, text.clone()));
                continue;
            }
            // Two programs cannot share a shortcut, and most people would not know what to do.
            let letter = text.rsplit('+').next().unwrap_or_default();
            let others = ["Ctrl+Alt+Shift+", "Ctrl+Shift+Super+"].map(|m| format!("{m}{letter}"));
            match others.into_iter().find_map(|other| Some((register(&other).ok()?, other))) {
                Some((key, other)) => {
                    tracing::info!("Another program uses {text}, so {other} does the same");
                    self.active.push((key, action, other.clone()));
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
        self.active.iter().find(|(key, ..)| key.id() == id).map(|(_, action, _)| *action)
    }

    /// The keys that do something right now.
    fn keys(&self, wanted: &str) -> Option<&str> {
        self.active.iter().find(|(_, action, _)| *action == wanted).map(|(.., keys)| keys.as_str())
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
