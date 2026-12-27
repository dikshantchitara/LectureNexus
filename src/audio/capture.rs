//! Producer thread: records what the default output device plays (WASAPI loopback).
//!
//! User commands go through this thread so that audio recorded before a command always reaches
//! the transcriber before the command does.

use super::FrontEnd;
use super::chunker::AudioChunk;
use crate::config::Settings;
use crate::engine::Msg;
use crate::events::{Emit, Event};
use crate::media::{Video, VideoTime, Watcher};
use anyhow::Result;
use chrono::Local;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use wasapi::{
    AudioCaptureClient, AudioClient, DeviceEnumerator, Direction, Handle, SampleType, StreamMode,
    WaveFormat,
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

    // The device replaces this format when its stream opens.
    let new_front = || FrontEnd::new(settings.get().silence_rms, 48_000, 2);
    let mut front = new_front()?;
    let mut media = VideoClock::new()?;
    let mut stream: Option<Stream> = None;
    let mut chunks = Vec::new();
    let mut in_session = false;
    let mut device_lost = false;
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
                if !in_session {
                    front = new_front()?;
                    media.reset();
                    tx.send(Msg::Begin(Local::now()))?;
                    in_session = true;
                }
                let cfg = settings.get();
                media.follow_video = cfg.follow_video;
                let look = cfg.follow_video || cfg.auto_record;
                media.watcher.look_every(if look { LOOK } else { Duration::ZERO });
                quiet_since = None;
                recording = Some((Instant::now(), front.position()));
            }
            Some(Cmd::Pause) if recording.is_some() => {
                recording = None;
                stream = None;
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
                stream = None;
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
            match record(&mut stream, &mut front, &mut chunks) {
                Ok(()) if device_lost => {
                    device_lost = false;
                    emit(Event::Recovered);
                }
                Ok(()) => {}
                Err(e) => {
                    if !device_lost {
                        tracing::warn!("Audio device lost, retrying: {e:#}");
                        emit(Event::Problem { text: "No audio output device found".into() });
                    }
                    device_lost = true;
                    stream = None;
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            // Loopback delivers nothing while no app plays sound, so the session clock comes
            // from wall time. Small lags are just packets still on their way.
            let behind = base + since.elapsed().as_secs_f64() - front.position();
            let idle = stream.as_ref().is_none_or(|s| s.idle);
            if idle && behind > 0.3 {
                front.push_silence(behind, &mut chunks);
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

/// Waits for the next audio, opening or switching the device first when needed.
fn record(
    stream: &mut Option<Stream>,
    front: &mut FrontEnd,
    chunks: &mut Vec<AudioChunk>,
) -> Result<()> {
    if stream.as_mut().is_some_and(|s| s.device_changed()) {
        tracing::info!("Default output device changed");
        *stream = None;
    }
    let s = match stream {
        Some(s) => s,
        None => {
            let s = Stream::open()?;
            front.set_format(s.rate, s.channels)?;
            stream.insert(s)
        }
    };
    s.read(front, chunks)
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
    device_id: String,
    checked: Instant,
    rate: usize,
    channels: usize,
    bytes: VecDeque<u8>,
    /// The last wait timed out: nothing is playing.
    idle: bool,
}

impl Stream {
    fn open() -> Result<Self> {
        let enumerator = DeviceEnumerator::new()?;
        let device = enumerator.get_default_device(Direction::Render)?;
        let mut client = device.get_iaudioclient()?;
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
        client.start_stream()?;
        let name = device.get_friendlyname().unwrap_or_default();
        tracing::info!("Recording \"{name}\" at {rate} Hz, {channels} channels");
        Ok(Self {
            client,
            capture,
            ready,
            enumerator,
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
        let current = self.enumerator.get_default_device(Direction::Render);
        current.and_then(|d| d.get_id()).is_ok_and(|id| id != self.device_id)
    }

    fn read(&mut self, front: &mut FrontEnd, chunks: &mut Vec<AudioChunk>) -> Result<()> {
        // A timeout is normal when nothing plays. A lost device fails the next call instead.
        self.ready.wait_for_event(WAIT_MS).ok();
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
        front.push(samples, chunks)?;
        self.bytes.clear();
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.client.stop_stream().ok();
    }
}
