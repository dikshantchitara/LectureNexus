//! Asks Windows which video is playing (the same source as the volume flyout's media controls).

use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::HSTRING;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Playback,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Video {
    pub title: String,
    /// The channel on YouTube, the site's address on most others.
    pub author: String,
}

#[derive(Debug, Clone)]
pub struct Playing {
    pub video: Video,
    clock: Option<Clock>,
}

#[derive(Debug, Clone, Copy)]
struct Clock {
    position: f64,
    rate: f64,
    at: Instant,
}

/// Where a piece of audio sits in its video, in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoTime {
    pub start: f64,
    /// Playback speed: at 2x, one recorded second covers two seconds of video.
    pub rate: f64,
}

impl Playing {
    /// The video position `ago` seconds before now. `None` if the player does not report one.
    pub fn time(&self, ago: f64) -> Option<VideoTime> {
        let c = self.clock?;
        let start = c.position + (c.at.elapsed().as_secs_f64() - ago) * c.rate;
        Some(VideoTime { start: start.max(0.0), rate: c.rate })
    }
}

pub struct Watcher {
    now: Arc<Mutex<Option<Playing>>>,
    /// Milliseconds between looks, 0 for off.
    pause: Arc<AtomicU64>,
    thread: Thread,
}

impl Watcher {
    pub fn spawn() -> std::io::Result<Self> {
        let now = Arc::new(Mutex::new(None));
        let pause = Arc::new(AtomicU64::new(0));
        let (shared, wanted) = (now.clone(), pause.clone());
        let thread = std::thread::Builder::new().name("media".into()).spawn(move || {
            // Already initialised is fine too, so the result does not matter.
            let _ = wasapi::initialize_mta();
            let mut manager = None;
            // The player being followed.
            let mut player = None;
            loop {
                let pause = wanted.load(Ordering::Relaxed);
                if pause == 0 {
                    player = None;
                    std::thread::park();
                    continue;
                }
                let found = playing(&mut manager, &mut player);
                if let Err(e) = &found {
                    tracing::debug!("Cannot read what is playing: {e}");
                }
                *shared.lock().unwrap() = found.ok().flatten();
                std::thread::park_timeout(Duration::from_millis(pause));
            }
        })?;
        Ok(Self { now, pause, thread: thread.thread().clone() })
    }

    /// Looks at the player this often. Zero stops looking.
    pub fn look_every(&self, pause: Duration) {
        let pause = pause.as_millis() as u64;
        let before = self.pause.swap(pause, Ordering::Relaxed);
        if pause == 0 {
            *self.now.lock().unwrap() = None;
        } else if before != pause {
            self.thread.unpark();
        }
    }

    pub fn now(&self) -> Option<Playing> {
        self.now.lock().unwrap().clone()
    }
}

fn playing(
    manager: &mut Option<Manager>,
    player: &mut Option<HSTRING>,
) -> windows::core::Result<Option<Playing>> {
    let manager = match manager {
        Some(m) => m,
        None => manager.insert(Manager::RequestAsync()?.join()?),
    };
    let is_playing = |s: &Session| {
        s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|p| p == Playback::Playing)
    };
    let find = |wanted: &dyn Fn(&Session) -> bool| {
        manager.GetSessions().ok()?.into_iter().find(|s| is_playing(s) && wanted(s))
    };
    // Stay with one player while it plays, so that a sound elsewhere does not split the notes.
    // After that, the "current" one can be a paused music app, so any playing one will do.
    let same = |s: &Session| player.is_some() && s.SourceAppUserModelId().ok() == *player;
    let Some(session) = find(&same)
        .or_else(|| manager.GetCurrentSession().ok().filter(is_playing))
        .or_else(|| find(&|_| true))
    else {
        return Ok(None);
    };
    *player = session.SourceAppUserModelId().ok();
    let properties = session.TryGetMediaPropertiesAsync()?.join()?;
    let title = clean_title(&properties.Title()?.to_string());
    if title.is_empty() {
        return Ok(None);
    }
    let author = clean_author(&properties.Artist()?.to_string());
    Ok(Some(Playing { video: Video { title, author }, clock: clock(&session).ok().flatten() }))
}

fn clock(session: &Session) -> windows::core::Result<Option<Clock>> {
    const TICKS: f64 = 1e7;
    const YEARS_1601_TO_1970: f64 = 11_644_473_600.0;
    let timeline = session.GetTimelineProperties()?;
    // Live streams and simple players report no length, and then no useful position either.
    if timeline.EndTime()?.Duration <= 0 {
        return Ok(None);
    }
    let rate = session.GetPlaybackInfo()?.PlaybackRate().and_then(|r| r.Value()).unwrap_or(1.0);
    // Players report the position only when something changes, along with when that was.
    let reported = timeline.LastUpdatedTime()?.UniversalTime as f64 / TICKS - YEARS_1601_TO_1970;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    let position =
        timeline.Position()?.Duration as f64 / TICKS + (now - reported).max(0.0) * rate;
    Ok(Some(Clock { position, rate, at: Instant::now() }))
}

/// Drops the parts browsers add: "(3) Binary Trees - YouTube".
fn clean_title(title: &str) -> String {
    let title = title.trim();
    let title = match title.strip_prefix('(').and_then(|t| t.split_once(") ")) {
        Some((count, rest)) if count.trim_end_matches('+').parse::<u32>().is_ok() => rest,
        _ => title,
    };
    title.strip_suffix(" - YouTube").unwrap_or(title).trim().to_owned()
}

fn clean_author(author: &str) -> String {
    author.trim().trim_start_matches("www.").trim_end_matches(" - Topic").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_lose_browser_noise_only() {
        assert_eq!(clean_title("(3) Binary Trees - YouTube"), "Binary Trees");
        assert_eq!(clean_title("(Hindi) Stack in C"), "(Hindi) Stack in C");
        assert_eq!(clean_author("www.udemy.com"), "udemy.com");
    }

    #[test]
    fn position_accounts_for_speed_and_delay() {
        let at = Instant::now() - Duration::from_secs(10);
        let video = Video { title: "t".into(), author: String::new() };
        let p = Playing { video, clock: Some(Clock { position: 100.0, rate: 2.0, at }) };
        let t = p.time(5.0).unwrap();
        assert!((t.start - 110.0).abs() < 0.1, "{t:?}");
    }
}
