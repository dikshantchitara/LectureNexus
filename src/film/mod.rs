//! Records a screen or a window as a video, with the sound that the recorder hears.
//!
//! Pictures and sound are both stamped by the same Windows counter, and [`Clock`] turns its ticks
//! into recorded time. That keeps them together, across pauses too, and makes a time in the notes
//! the same time in the video.

pub mod cut;
pub mod tabs;
pub mod targets;

mod encoder;
mod screen;

use crate::config::Quality;
use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{RecvTimeoutError, Sender, bounded, unbounded};
use encoder::Encoder;
use screen::{Gpu, Screen};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use targets::Target;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, GetSystemPowerStatus, SYSTEM_POWER_STATUS,
    SetThreadExecutionState,
};
use windows::core::HSTRING;

/// Samples per second of the sound in a video, for each of its two channels.
pub const SOUND_RATE: usize = 48_000;
/// Less room than this on the disk ends the video, while there is enough left for the notes.
const ROOM: u64 = 500_000_000;
const ROOM_CHECK: Duration = Duration::from_secs(5);
/// A video whose pictures are behind for this long would only get further behind.
const TOO_SLOW: Duration = Duration::from_secs(10);
/// How long the end of a video may take to catch up.
const LAST_PICTURES: Duration = Duration::from_secs(5);

/// Windows' own counter, in units of 100 ns.
fn ticks() -> i64 {
    let (mut count, mut rate) = (0, 1);
    // SAFETY: plain Win32 calls on two locals, which cannot fail since Windows XP.
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut rate);
    }
    (i128::from(count) * 10_000_000 / i128::from(rate.max(1))) as i64
}

/// Recorded time in seconds, which stands still while the recording is paused.
#[derive(Default)]
pub struct Clock(Mutex<(f64, Option<i64>)>);

impl Clock {
    pub fn start(&self, from: f64) {
        *self.0.lock().unwrap() = (from, Some(ticks()));
    }

    pub fn stop(&self, at: f64) {
        *self.0.lock().unwrap() = (at, None);
    }

    /// The time at a tick, or `None` while it is paused. A tick from before the start, or from
    /// the pause, has the time that it would have had without them.
    pub fn at(&self, tick: i64) -> Option<f64> {
        let (base, since) = *self.0.lock().unwrap();
        Some(base + (tick - since?) as f64 / 1e7)
    }

    pub fn now(&self) -> Option<f64> {
        self.at(ticks())
    }
}

/// Why a video ended by itself.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    /// The window that was recorded is gone.
    Closed,
    Failed(String),
}

/// A video that is being recorded.
pub struct Film {
    path: PathBuf,
    /// Kept open, because the size is asked for all the time.
    file: std::fs::File,
    sound: Sender<Vec<f32>>,
    end: Arc<Mutex<Option<End>>>,
    thread: JoinHandle<()>,
}

impl Film {
    /// Returns once the first picture can be taken, or with the reason why none can.
    pub fn start(target: Target, quality: Quality, path: &Path, clock: Arc<Clock>) -> Result<Self> {
        std::fs::create_dir_all(path.parent().unwrap_or(path))?;
        let folder = path.parent().unwrap_or(path).to_owned();
        if free_space(&folder).is_some_and(|free| free < 2 * ROOM) {
            bail!("The disk is almost full");
        }
        let (sound, sounds) = unbounded::<Vec<f32>>();
        let (ready, is_ready) = bounded(1);
        let end = Arc::new(Mutex::new(None));
        let (shared, file) = (end.clone(), path.to_owned());
        let work = move || -> Result<Option<End>> {
            let opened = open(target, quality, &file);
            let (screen, mut encoder) = match opened {
                Ok(both) => both,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return Ok(None);
                }
            };
            let _ = ready.send(Ok(()));
            // A lecture is often watched without touching the PC. This ends with the thread.
            // SAFETY: plain Win32 call.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
            let result = record(screen, &mut encoder, &sounds, &clock, quality, &folder);
            // Also after a failure, to keep what there is.
            encoder.finish()?;
            result
        };
        let thread = std::thread::Builder::new().name("film".into()).spawn(move || {
            let result = work().unwrap_or_else(|e| {
                tracing::error!("The video stopped: {e:#}");
                Some(End::Failed(format!("The video stopped: {e:#}")))
            });
            *shared.lock().unwrap() = result;
        })?;
        is_ready.recv().unwrap_or_else(|_| Err(anyhow!("The video recorder crashed")))?;
        tracing::info!("Recording a video of {target}");
        let file = std::fs::File::open(path).context("The video cannot be written")?;
        Ok(Self { path: path.to_owned(), file, sound, end, thread })
    }

    /// Adds sound, two channels in turn. It follows directly on what was added before.
    pub fn sound(&self, samples: Vec<f32>) {
        // Fails only when the video has ended, which `take_end` tells.
        let _ = self.sound.send(samples);
    }

    /// Why the video has ended by itself, once.
    pub fn take_end(&self) -> Option<End> {
        self.end.lock().unwrap().take()
    }

    pub fn size(&self) -> u64 {
        self.file.metadata().map_or(0, |m| m.len())
    }

    /// Ends the video and returns its file, unless there is nothing in it.
    pub fn finish(self) -> Option<PathBuf> {
        drop(self.sound);
        let _ = self.thread.join();
        let written = self.path.metadata().is_ok_and(|m| m.len() > 0);
        written.then_some(self.path)
    }
}

/// The strongest graphics card, if it can record. The one that shows the desktop is busy with the
/// lecture, and in a laptop it shares its power with the processor. On battery the other one stays
/// asleep, because it would empty it soon.
fn spare_card() -> Option<IDXGIAdapter1> {
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: plain Win32 call on a local.
    let known = unsafe { GetSystemPowerStatus(&mut power) }.is_ok();
    if known && power.ACLineStatus == 0 {
        return None;
    }
    let card = Gpu::strongest().and_then(|card| Ok(encoder::can_encode(&card)?.then_some(card)));
    card.unwrap_or_else(|e| {
        tracing::warn!("Cannot look for a second graphics card: {e:#}");
        None
    })
}

fn open(target: Target, quality: Quality, file: &Path) -> Result<(Screen, Encoder)> {
    wasapi::initialize_mta().ok()?;
    target.open_up()?;
    if let Some(card) = spare_card() {
        let opened = Gpu::new(Some(&card)).and_then(|gpu| {
            let screen = Screen::open(&gpu, target)?;
            let encoder = Encoder::create(&gpu, file, screen.size, quality, true)?;
            Ok((screen, encoder))
        });
        match opened {
            Ok(both) => return Ok(both),
            Err(e) => tracing::warn!("The second graphics card cannot record, the first one does it: {e:#}"),
        }
    }
    let gpu = Gpu::new(None).context("The graphics of this PC cannot record videos")?;
    let screen = Screen::open(&gpu, target)?;
    // Some PCs have an encoder that does not get along with the graphics that show the screen.
    let encoder = Encoder::create(&gpu, file, screen.size, quality, true).or_else(|e| {
        tracing::warn!("No hardware encoder, the processor does it: {e:#}");
        Encoder::create(&gpu, file, screen.size, quality, false)
    });
    Ok((screen, encoder.context("This PC cannot write videos")?))
}

/// Works until the sound ends, the window closes, or the disk is full.
fn record(
    mut screen: Screen,
    encoder: &mut Encoder,
    sounds: &crossbeam_channel::Receiver<Vec<f32>>,
    clock: &Clock,
    quality: Quality,
    folder: &Path,
) -> Result<Option<End>> {
    let step = Duration::from_secs_f64(1.0 / f64::from(quality.pictures()));
    let mut next = Instant::now();
    let mut checked = Instant::now();
    // The latest recorded time, and when the pictures were last less than a second behind it.
    let mut time = 0.0;
    let mut in_step = Instant::now();
    loop {
        match sounds.recv_deadline(next) {
            Ok(samples) => {
                encoder.sound(&samples)?;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                // The encoder may need a moment for the last pictures.
                let end = Instant::now() + LAST_PICTURES;
                while encoder.show(&screen, time)? > 0 && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Ok(None);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        next = (next + step).max(Instant::now());
        // Also in a pause, because what changes then is not sent again later.
        screen.look()?;
        if let Some(now) = clock.now() {
            time = now;
        }
        if encoder.show(&screen, time)? < i64::from(quality.pictures()) {
            in_step = Instant::now();
        } else if in_step.elapsed() > TOO_SLOW {
            let text = "This PC is too slow for this video, choose a smaller Video quality in Settings";
            return Ok(Some(End::Failed(text.into())));
        }
        if screen.is_gone() {
            return Ok(Some(End::Closed));
        }
        if checked.elapsed() > ROOM_CHECK {
            checked = Instant::now();
            if free_space(folder).is_some_and(|free| free < ROOM) {
                return Ok(Some(End::Failed("The disk is almost full, so the video ended here".into())));
            }
        }
    }
}

/// Bytes that can still be written to the disk of a folder.
fn free_space(folder: &Path) -> Option<u64> {
    let mut free = 0;
    // SAFETY: plain Win32 call on a local.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_stands_still_in_a_pause() {
        let clock = Clock::default();
        assert_eq!(clock.now(), None);
        let before = ticks();
        std::thread::sleep(Duration::from_millis(5));
        clock.start(10.0);
        assert!(clock.at(before).unwrap() < 10.0);
        std::thread::sleep(Duration::from_millis(50));
        let now = clock.now().unwrap();
        assert!((10.05..10.5).contains(&now), "{now}");
        clock.stop(now);
        assert_eq!(clock.now(), None);
    }

    /// Records `FILM_TARGET` (part of a window's title, or the main screen) into `FILM_FILE`.
    #[test]
    #[ignore = "records what is on the screen"]
    fn records_a_window() {
        let title = std::env::var("FILM_TARGET").unwrap_or_default();
        let file = PathBuf::from(std::env::var("FILM_FILE").expect("FILM_FILE"));
        let choices = targets::list();
        println!("{choices:#?}");
        let target = choices
            .iter()
            .find(|c| !title.is_empty() && c.name.contains(&title))
            .map_or(Target::default(), |c| c.id);
        std::fs::write(file.with_extension("bmp"), target.picture().unwrap()).unwrap();
        for quality in [Quality::Small, Quality::Normal, Quality::Sharp] {
            let clock = Arc::new(Clock::default());
            let file = file.with_file_name(format!("{quality:?}.mp4"));
            let film = Film::start(target, quality, &file, clock.clone()).unwrap();
            clock.start(0.0);
            for n in 0..60 {
                std::thread::sleep(Duration::from_millis(100));
                let sound = (0..SOUND_RATE / 10)
                    .flat_map(|i| [((n * SOUND_RATE / 10 + i) as f32 * 0.05).sin() * 0.2; 2])
                    .collect();
                film.sound(sound);
                assert_eq!(film.take_end(), None);
            }
            assert_eq!(film.finish().as_deref(), Some(file.as_path()));
        }
    }
}
