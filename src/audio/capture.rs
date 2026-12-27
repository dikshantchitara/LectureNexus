//! Producer thread: records what the default output device plays (WASAPI loopback), the default
//! microphone, or both.
//!
//! User commands go through this thread so that audio recorded before a command always reaches
//! the transcriber before the command does.

use super::chunker::AudioChunk;
use super::{FrontEnd, Input};
use crate::config::{Config, Listen, Settings, Style};
use crate::engine::Msg;
use crate::events::{Emit, Event};
use crate::media::{Video, VideoTime, Watcher};
use anyhow::Result;
use chrono::Local;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use wasapi::{
    AudioCaptureClient, AudioClient, AudioClientProperties, DeviceEnumerator, Direction, Handle,
    SampleType, StreamCategory, StreamMode, WaveFormat,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

/// About 45 minutes of backlog, 170 MB at most.
pub const CHANNEL_CAPACITY: usize = 110;
/// Slots that audio never takes, so that sending a command cannot stall capture.
const RESERVED_SLOTS: usize = 10;
/// How much audio Windows holds for us if this thread is late.
const DEVICE_BUFFER_HNS: i64 = 10_000_000;
const WAIT_MS: u32 = 200;
/// Shorter with two devices, because only one of them is waited for.
const WAIT_BOTH_MS: u32 = 50;
/// How often a missing device is tried again.
const RETRY: Duration = Duration::from_secs(1);
const DEVICE_CHECK: Duration = Duration::from_secs(1);

/// How often the player is checked while recording.
const LOOK: Duration = Duration::from_millis(500);
/// How often an idle recorder wakes up. Commands wake it at once.
const IDLE_TICK: Duration = Duration::from_secs(2);
/// Silence from the player after which automatic recording finishes. Long enough for an advert
/// to load or a question to be thought about.
const ENDED: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Start,
    Pause,
    /// Write the notes so far and carry on.
    Save,
    /// End the lecture and write its notes.
    Finish,
    Quit,
}

pub fn run(cmds: Receiver<Cmd>, tx: Sender<Msg>, settings: &Settings, emit: &Emit) -> Result<()> {
    wasapi::initialize_mta().ok()?;
    // SAFETY: plain Win32 call on the pseudo-handle of the current thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };

    let (mut sources, mut front) = open_sources(&settings.get())?;
    let mut media = VideoClock::new()?;
    let mut chunks = Vec::new();
    let mut in_session = false;
    // For automatic recording: the video the user finished by hand, which must not start again,
    // and since when nothing has been playing.
    let mut declined: Option<Video> = None;
    let mut quiet_since: Option<Instant> = None;
    // While recording: when it (re)started, and the session time at that moment.
    let mut recording: Option<(Instant, f64)> = None;

    loop {
        let cmd = if recording.is_some() {
            match cmds.try_recv() {
                Ok(cmd) => Some(cmd),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Cmd::Quit),
            }
        } else {
            match cmds.recv_timeout(IDLE_TICK) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Disconnected) => Some(Cmd::Quit),
                Err(RecvTimeoutError::Timeout) if in_session => None,
                Err(RecvTimeoutError::Timeout) => {
                    media.watcher.look_every(idle_look(settings));
                    let playing = media.watcher.now().map(|p| p.video);
                    if playing.is_some() && playing != declined && settings.get().auto_record {
                        emit(Event::PlaybackStarted);
                    }
                    if playing.is_none() || playing != declined {
                        declined = playing;
                    }
                    None
                }
            }
        };
        match cmd {
            Some(Cmd::Start) if recording.is_none() => {
                let cfg = settings.get();
                if !in_session {
                    (sources, front) = open_sources(&cfg)?;
                    media.reset();
                    tx.send(Msg::Begin(Local::now(), cfg.kind))?;
                    in_session = true;
                    // A video on the side does not split a meeting.
                    media.follow_video =
                        cfg.follow_video && cfg.kind != Style::Meeting && cfg.listen != Listen::Mic;
                }
                let look = media.follow_video || cfg.auto_record;
                media.watcher.look_every(if look { LOOK } else { Duration::ZERO });
                quiet_since = None;
                recording = Some((Instant::now(), front.position()));
            }
            Some(Cmd::Pause) if recording.is_some() => {
                recording = None;
                sources.iter_mut().for_each(Source::close);
                front.flush(&mut chunks);
                media.watcher.look_every(Duration::ZERO);
            }
            Some(Cmd::Save) => {
                front.cut(&mut chunks);
                send_chunks(&tx, &mut chunks, &media)?;
                tx.send(Msg::Save)?;
            }
            Some(Cmd::Finish) => {
                recording = None;
                sources.iter_mut().for_each(Source::close);
                in_session = false;
                front.flush(&mut chunks);
                declined = media.watcher.now().map(|p| p.video);
                media.watcher.look_every(idle_look(settings));
                send_chunks(&tx, &mut chunks, &media)?;
                tx.send(Msg::Finish)?;
            }
            Some(Cmd::Quit) => {
                front.flush(&mut chunks);
                send_chunks(&tx, &mut chunks, &media)?;
                tx.send(Msg::Quit)?;
                return Ok(());
            }
            Some(Cmd::Start | Cmd::Pause) | None => {}
        }

        if let Some((since, base)) = recording {
            if let Some(video) = media.changed() {
                // Everything heard until now belongs to the previous video.
                front.flush(&mut chunks);
                send_chunks(&tx, &mut chunks, &media)?;
                tx.send(Msg::Video { video, at: front.position() })?;
            }
            if settings.get().auto_record {
                if media.watcher.now().is_some() {
                    quiet_since = None;
                } else if quiet_since.get_or_insert_with(Instant::now).elapsed() > ENDED {
                    quiet_since = None;
                    emit(Event::PlaybackEnded);
                }
            }
            let wait = if sources.len() > 1 { WAIT_BOTH_MS } else { WAIT_MS };
            for (n, source) in sources.iter_mut().enumerate() {
                source.record(n, if n == 0 { wait } else { 0 }, &mut front, &mut chunks, emit);
                // Loopback delivers nothing while no app plays sound, so the session clock comes
                // from wall time. Small lags are just packets still on their way.
                let behind = base + since.elapsed().as_secs_f64() - front.position_of(n);
                if source.is_idle() && behind > 0.3 {
                    front.push_silence(n, behind, &mut chunks);
                }
            }
            let values = front.take_meter();
            if !values.is_empty() {
                emit(Event::Levels { values });
            }
        }
        send_chunks(&tx, &mut chunks, &media)?;
        media.follow(&front);
    }
}

/// How often to look at the player while idle: only automatic recording needs to know.
fn idle_look(settings: &Settings) -> Duration {
    if settings.get().auto_record { Duration::from_secs(2) } else { Duration::ZERO }
}

/// Knows which video is playing and where the audio being buffered sits in it.
struct VideoClock {
    watcher: Watcher,
    /// Off means the whole recording is one document.
    follow_video: bool,
    current: Option<Video>,
    /// Session time where the pending chunk starts, and its place in the video. Noted right
    /// when the chunk starts, because the user can seek or pause before it is sent.
    anchor: Option<(f64, Option<VideoTime>)>,
}

impl VideoClock {
    fn new() -> Result<Self> {
        Ok(Self { watcher: Watcher::spawn()?, follow_video: true, current: None, anchor: None })
    }

    fn reset(&mut self) {
        (self.current, self.anchor) = (None, None);
    }

    /// The new video, once, when it is a different one. A video that merely stops or closes is
    /// still the current one, since its last words may be on their way.
    fn changed(&mut self) -> Option<Video> {
        let playing = self.watcher.now().filter(|_| self.follow_video)?.video;
        (self.current.as_ref() != Some(&playing)).then(|| {
            self.anchor = None;
            self.current.insert(playing).clone()
        })
    }

    fn follow(&mut self, front: &FrontEnd) {
        let start = front.pending_start();
        if !self.follow_video {
            return;
        }
        if start != self.anchor.map(|a| a.0) {
            self.anchor = start.map(|at| {
                let ago = front.position() - at;
                (at, self.watcher.now().and_then(|p| p.time(ago)))
            });
        }
    }

    fn time_of(&self, chunk: &AudioChunk) -> Option<VideoTime> {
        self.anchor.filter(|(at, _)| *at == chunk.start)?.1
    }
}

/// The devices to record, and the mixer for them.
fn open_sources(cfg: &Config) -> Result<(Vec<Source>, FrontEnd)> {
    let microphones: &[bool] = match cfg.listen {
        Listen::Pc => &[false],
        Listen::Both => &[false, true],
        Listen::Mic => &[true],
    };
    let input = |&microphone: &bool| Input { rate: 48_000, channels: 2, microphone };
    let front = FrontEnd::new(cfg.silence_rms, &microphones.iter().map(input).collect::<Vec<_>>())?;
    let source = |&microphone: &bool| Source { microphone, stream: None, failed: None };
    Ok((microphones.iter().map(source).collect(), front))
}

/// A device that is recorded, and found again when it is unplugged or replaced.
struct Source {
    microphone: bool,
    stream: Option<Stream>,
    /// When it was last tried in vain.
    failed: Option<Instant>,
}

impl Source {
    fn close(&mut self) {
        (self.stream, self.failed) = (None, None);
    }

    fn is_idle(&self) -> bool {
        self.stream.as_ref().is_none_or(|s| s.idle)
    }

    /// Takes in what the device has, waiting up to `wait` milliseconds for it.
    fn record(
        &mut self,
        n: usize,
        wait: u32,
        front: &mut FrontEnd,
        chunks: &mut Vec<AudioChunk>,
        emit: &Emit,
    ) {
        if self.failed.is_some_and(|at| at.elapsed() < RETRY) {
            return std::thread::sleep(Duration::from_millis(wait.into()));
        }
        match self.try_record(n, wait, front, chunks) {
            Ok(()) if self.failed.take().is_some() => emit(Event::Recovered),
            Ok(()) => {}
            Err(e) => {
                self.stream = None;
                if self.failed.replace(Instant::now()).is_none() {
                    let text = if self.microphone {
                        "The microphone cannot be used. Plug one in, or allow it in Windows \
                         Settings under Privacy, Microphone"
                    } else {
                        "No speakers or headphones found to record from"
                    };
                    tracing::warn!("{text}: {e:#}");
                    emit(Event::Problem { text: text.into() });
                }
            }
        }
    }

    fn try_record(
        &mut self,
        n: usize,
        wait: u32,
        front: &mut FrontEnd,
        chunks: &mut Vec<AudioChunk>,
    ) -> Result<()> {
        if self.stream.as_mut().is_some_and(|s| s.device_changed()) {
            tracing::info!("The default audio device changed");
            self.stream = None;
        }
        let stream = match &mut self.stream {
            Some(s) => s,
            None => {
                let s = Stream::open(self.microphone)?;
                front.set_format(n, s.rate, s.channels)?;
                self.stream.insert(s)
            }
        };
        stream.read(n, wait, front, chunks)
    }
}

fn send_chunks(tx: &Sender<Msg>, chunks: &mut Vec<AudioChunk>, media: &VideoClock) -> Result<()> {
    for chunk in chunks.drain(..) {
        if tx.len() < CHANNEL_CAPACITY - RESERVED_SLOTS {
            let video_time = media.time_of(&chunk);
            tx.send(Msg::Audio { chunk, video_time })?;
        } else {
            // Blocking here would lose audio inside Windows without anyone noticing.
            tracing::error!("Transcription is 45 minutes behind, skipping audio at {:.0}s", chunk.start);
            tx.try_send(Msg::Skipped(chunk.end() - chunk.start)).ok();
        }
    }
    Ok(())
}

struct Stream {
    client: AudioClient,
    capture: AudioCaptureClient,
    ready: Handle,
    enumerator: DeviceEnumerator,
    direction: Direction,
    device_id: String,
    checked: Instant,
    rate: usize,
    channels: usize,
    bytes: VecDeque<u8>,
    /// The last wait timed out: nothing is playing.
    idle: bool,
}

impl Stream {
    fn open(microphone: bool) -> Result<Self> {
        let stream = Self::prepare(microphone)?;
        stream.client.start_stream()?;
        tracing::info!("Recording at {} Hz, {} channels", stream.rate, stream.channels);
        Ok(stream)
    }

    /// Everything but the start, so nothing is heard yet.
    fn prepare(microphone: bool) -> Result<Self> {
        let direction = if microphone { Direction::Capture } else { Direction::Render };
        let enumerator = DeviceEnumerator::new()?;
        let device = enumerator.get_default_device(direction)?;
        let mut client = device.get_iaudioclient()?;
        if microphone {
            // Asks for what calls use: less echo and noise, where the device can do that.
            let call = AudioClientProperties::new().set_category(StreamCategory::Communications);
            if let Err(e) = client.set_properties(call) {
                tracing::debug!("No echo reduction: {e}");
            }
        }
        let mix = client.get_mixformat()?;
        let (rate, channels) = (mix.get_samplespersec() as usize, mix.get_nchannels() as usize);
        // Same rate and channels as the device. Windows converts the sample type if it must.
        let format = WaveFormat::new(32, 32, SampleType::Float, rate, channels, None);
        let mode =
            StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: DEVICE_BUFFER_HNS };
        // Capturing from a render device is what selects loopback.
        client.initialize_client(&format, Direction::Capture, mode, None)?;
        let ready = client.set_get_eventhandle()?;
        let capture = client.get_audiocaptureclient()?;
        tracing::info!("Using \"{}\"", device.get_friendlyname().unwrap_or_default());
        Ok(Self {
            client,
            capture,
            ready,
            enumerator,
            direction,
            device_id: device.get_id()?,
            checked: Instant::now(),
            rate,
            channels,
            bytes: VecDeque::new(),
            idle: false,
        })
    }

    /// The old device keeps "working" after a switch to headphones, it just goes silent.
    fn device_changed(&mut self) -> bool {
        if self.checked.elapsed() < DEVICE_CHECK {
            return false;
        }
        self.checked = Instant::now();
        let current = self.enumerator.get_default_device(self.direction);
        current.and_then(|d| d.get_id()).is_ok_and(|id| id != self.device_id)
    }

    fn read(
        &mut self,
        n: usize,
        wait: u32,
        front: &mut FrontEnd,
        chunks: &mut Vec<AudioChunk>,
    ) -> Result<()> {
        if wait > 0 {
            // A timeout is normal when nothing plays. A lost device fails the next call instead.
            self.ready.wait_for_event(wait).ok();
        }
        while self.capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            let info = self.capture.read_from_device_to_deque(&mut self.bytes)?;
            if info.flags.data_discontinuity {
                tracing::debug!("Discontinuity at frame {}", info.index);
            }
        }
        self.idle = self.bytes.is_empty();
        let samples = self
            .bytes
            .make_contiguous()
            .as_chunks()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b));
        front.push(n, samples, chunks)?;
        self.bytes.clear();
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.client.stop_stream().ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the devices of a real PC. Nothing is recorded.
    #[test]
    #[ignore]
    fn the_default_devices_can_be_opened() {
        wasapi::initialize_mta().ok().unwrap();
        for microphone in [false, true] {
            let stream = Stream::prepare(microphone).unwrap();
            println!("microphone {microphone}: {} Hz, {} channels", stream.rate, stream.channels);
        }
    }
}
