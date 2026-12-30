//! Producer thread: records what the default output device plays (WASAPI loopback), the default
//! microphone, or both.
//!
//! User commands go through this thread so that audio recorded before a command always reaches
//! the transcriber before the command does.

use super::chunker::AudioChunk;
use super::soundtrack::Soundtrack;
use super::{FrontEnd, Input};
use crate::config::{Config, Listen, Make, Settings, Style};
use crate::engine::Msg;
use crate::events::{Emit, Event};
use crate::film::targets::Target;
use crate::film::{Clock, End, Film};
use crate::media::{Video, VideoTime, Watcher};
use crate::session::TRANSCRIPTS;
use anyhow::Result;
use chrono::Local;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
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
/// How often the window hears how loud it is. The line on it moves smoothly in between.
const TELL_LEVELS: Duration = Duration::from_millis(100);

/// How often the player is checked while recording.
const LOOK: Duration = Duration::from_millis(500);
/// How often an idle recorder wakes up. Commands wake it at once.
const IDLE_TICK: Duration = Duration::from_secs(2);
/// Silence from the player after which automatic recording finishes. Long enough for an advert
/// to load or a question to be thought about.
const ENDED: Duration = Duration::from_secs(45);
/// A source that brings nothing for this many seconds gets silence instead.
const IDLE: f64 = 0.3;
/// If nothing at all comes for this many seconds, the PC was asleep. That is not recorded.
const ASLEEP: f64 = 10.0;
/// Packets of sound this many seconds from their place are put where they belong. Less is normal.
const JITTER: f64 = 0.06;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    /// What to show in the video matters when a session begins, and only if it makes one.
    Start(Target),
    Pause,
    /// This moment matters.
    Mark,
    /// Whether the microphone is heard.
    Microphone(bool),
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

    let clock = Arc::new(Clock::default());
    let (mut sources, mut mixer) = open_sources(&settings.get())?;
    let mut media = VideoClock::new()?;
    let mut make = Make::Notes;
    let mut in_session = false;
    // For automatic recording: the video the user finished by hand, which must not start again,
    // and since when nothing has been playing.
    let mut declined: Option<Video> = None;
    let mut quiet_since: Option<Instant> = None;
    let mut told_size = Instant::now();
    let mut told_levels = Instant::now();
    let mut recording = false;

    loop {
        let cmd = if recording {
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
            Some(Cmd::Start(target)) if !recording => {
                let cfg = settings.get();
                if !in_session {
                    (sources, mixer) = open_sources(&cfg)?;
                    make = cfg.make;
                    tx.send(Msg::Begin(Local::now(), cfg.kind, make))?;
                    in_session = true;
                    if make.video() {
                        mixer.start_film(target, &cfg, &clock, emit);
                    }
                    // A video on the side does not split a meeting.
                    media.begin(
                        cfg.follow_video && cfg.kind != Style::Meeting && cfg.listen != Listen::Mic,
                        make.video(),
                    );
                }
                let look = media.follow_video || cfg.auto_record;
                media.watcher.look_every(if look { LOOK } else { Duration::ZERO });
                quiet_since = None;
                recording = true;
                let from = mixer.front.position();
                sources.iter_mut().for_each(|s| s.position = from);
                clock.start(from);
            }
            Some(Cmd::Pause) if recording => {
                recording = false;
                mixer.pause(&mut sources, &clock);
                media.watcher.look_every(Duration::ZERO);
            }
            Some(Cmd::Mark) if in_session => {
                let playing = media.watcher.now().filter(|_| media.splits());
                let in_video = playing.and_then(|p| p.time(0.0)).map(|t| t.start);
                tx.send(Msg::Mark { at: mixer.front.position(), in_video })?;
            }
            Some(Cmd::Microphone(on)) => {
                for microphone in sources.iter_mut().filter(|s| s.microphone) {
                    microphone.close();
                    microphone.muted = !on;
                }
            }
            Some(Cmd::Save) if make.notes() => {
                mixer.front.cut(&mut mixer.chunks);
                send_chunks(&tx, &mut mixer.chunks, &media)?;
                tx.send(Msg::Save)?;
            }
            Some(Cmd::Finish) => {
                recording = false;
                in_session = false;
                mixer.pause(&mut sources, &clock);
                declined = media.watcher.now().map(|p| p.video);
                media.watcher.look_every(idle_look(settings));
                if make.notes() {
                    send_chunks(&tx, &mut mixer.chunks, &media)?;
                }
                tx.send(Msg::Finish(mixer.finish_film()))?;
            }
            Some(Cmd::Quit) => {
                mixer.pause(&mut sources, &clock);
                if make.notes() {
                    send_chunks(&tx, &mut mixer.chunks, &media)?;
                }
                if let Some(film) = mixer.finish_film() {
                    tx.send(Msg::Finish(Some(film)))?;
                }
                tx.send(Msg::Quit)?;
                return Ok(());
            }
            _ => {}
        }

        if recording {
            if let Some(video) = media.changed() {
                if media.one_document {
                    // Only its name is of use.
                    media.follow_video = false;
                    if !settings.get().auto_record {
                        media.watcher.look_every(Duration::ZERO);
                    }
                    tx.send(Msg::Title(video))?;
                } else {
                    // Everything heard until now belongs to the previous video.
                    mixer.front.flush(&mut mixer.chunks);
                    send_chunks(&tx, &mut mixer.chunks, &media)?;
                    tx.send(Msg::Video { video, at: mixer.front.position() })?;
                }
            }
            if settings.get().auto_record {
                if media.watcher.now().is_some() {
                    quiet_since = None;
                } else if quiet_since.get_or_insert_with(Instant::now).elapsed() > ENDED {
                    quiet_since = None;
                    emit(Event::PlaybackEnded);
                }
            }
            let heard = sources.iter().map(|s| s.position).fold(0.0, f64::max);
            if clock.now().is_some_and(|now| now - heard > ASLEEP) {
                tracing::info!("The PC was asleep, going on from {heard:.0}s");
                sources.iter_mut().for_each(Source::close);
                clock.start(heard);
            }
            let wait = if sources.len() > 1 { WAIT_BOTH_MS } else { WAIT_MS };
            for (n, source) in sources.iter_mut().enumerate() {
                source.record(n, if n == 0 { wait } else { 0 }, &mut mixer, &clock, emit);
                // Loopback delivers nothing while no app plays sound. What is on its way may still
                // belong to the last moment.
                let behind = clock.now().map_or(0.0, |now| now - source.position);
                if source.is_idle() && behind > IDLE {
                    mixer.push_silence(n, behind - IDLE / 3.0);
                    source.position += behind - IDLE / 3.0;
                }
            }
            mixer.send_film_sound();
            if told_levels.elapsed() > TELL_LEVELS {
                told_levels = Instant::now();
                let values = mixer.front.take_meter();
                if !values.is_empty() {
                    emit(Event::Levels { values });
                }
            }
        }
        if let Some((film, _)) = &mixer.film {
            if let Some(end) = film.take_end() {
                // Without its window, the lecture or meeting is over too.
                let stop = end == End::Closed || !make.notes();
                let text = match end {
                    End::Closed => "The window was closed, so the recording has ended".to_owned(),
                    End::Failed(text) => text,
                };
                tracing::warn!("{text}");
                emit(Event::VideoEnded { text, stop });
            }
            if told_size.elapsed() > Duration::from_secs(1) {
                told_size = Instant::now();
                emit(Event::Filming { bytes: film.size() });
            }
        }
        if make.notes() {
            send_chunks(&tx, &mut mixer.chunks, &media)?;
        } else {
            mixer.chunks.clear();
        }
        media.follow(&mixer.front);
    }
}

/// Where all that is heard comes together: for the transcriber, and for a video if there is one.
struct Mixer {
    front: FrontEnd,
    /// Ready for the transcriber.
    chunks: Vec<AudioChunk>,
    film: Option<(Film, Soundtrack)>,
}

impl Mixer {
    fn start_film(&mut self, target: Target, cfg: &Config, clock: &Arc<Clock>, emit: &Emit) {
        // It moves next to its note at the end. If the app never gets there, it is found here.
        let name = format!("{FILMING}{}.mp4", Local::now().format("%Y-%m-%d %H-%M-%S"));
        let path = cfg.output_dir.join(TRANSCRIPTS).join(name);
        let sources = if cfg.listen == Listen::Both { 2 } else { 1 };
        let film = Film::start(target, cfg.quality, &path, clock.clone())
            .and_then(|film| Ok((film, Soundtrack::new(sources)?)));
        match film {
            Ok(film) => self.film = Some(film),
            Err(e) => {
                tracing::error!("No video: {e:#}");
                let notes = if cfg.make.notes() { ". Only notes are being made" } else { "" };
                let text = format!("The video cannot be recorded: {e:#}{notes}");
                emit(Event::VideoEnded { text, stop: !cfg.make.notes() });
            }
        }
    }

    fn set_format(&mut self, n: usize, rate: usize, channels: usize) -> Result<()> {
        if let Some((_, sound)) = &mut self.film {
            sound.set_format(n, rate, channels)?;
        }
        self.front.set_format(n, rate, channels)
    }

    fn push(&mut self, n: usize, samples: &[f32]) -> Result<()> {
        if let Some((_, sound)) = &mut self.film {
            sound.push(n, samples)?;
        }
        self.front.push(n, samples.iter().copied(), &mut self.chunks)
    }

    fn push_silence(&mut self, n: usize, seconds: f64) {
        if let Some((_, sound)) = &mut self.film {
            sound.push_silence(n, seconds);
        }
        self.front.push_silence(n, seconds, &mut self.chunks);
    }

    fn send_film_sound(&mut self) {
        if let Some((film, sound)) = &mut self.film {
            film.sound(sound.take());
        }
    }

    /// Lets go of the devices, and brings everything to the same moment.
    fn pause(&mut self, sources: &mut [Source], clock: &Clock) {
        sources.iter_mut().for_each(Source::close);
        self.front.flush(&mut self.chunks);
        let at = self.front.position();
        clock.stop(at);
        if let Some((film, sound)) = &mut self.film {
            film.sound(sound.finish_at(at));
        }
    }

    fn finish_film(&mut self) -> Option<PathBuf> {
        self.film.take()?.0.finish()
    }
}

/// How often to look at the player while idle: only automatic recording needs to know.
fn idle_look(settings: &Settings) -> Duration {
    if settings.get().auto_record { Duration::from_secs(2) } else { Duration::ZERO }
}

/// Starts the names of videos that are being recorded.
pub const FILMING: &str = "recording ";

/// Knows which video is playing and where the audio being buffered sits in it.
struct VideoClock {
    watcher: Watcher,
    /// Off means the whole recording is one document.
    follow_video: bool,
    /// The session is one document, named after the first video.
    one_document: bool,
    current: Option<Video>,
    /// Session time where the pending chunk starts, and its place in the video. Noted right
    /// when the chunk starts, because the user can seek or pause before it is sent.
    anchor: Option<(f64, Option<VideoTime>)>,
}

impl VideoClock {
    fn new() -> Result<Self> {
        let watcher = Watcher::spawn()?;
        Ok(Self { watcher, follow_video: true, one_document: false, current: None, anchor: None })
    }

    fn begin(&mut self, follow_video: bool, one_document: bool) {
        (self.follow_video, self.one_document) = (follow_video, one_document);
        (self.current, self.anchor) = (None, None);
    }

    /// Whether times are places in the video that plays, not in the recording.
    fn splits(&self) -> bool {
        self.follow_video && !self.one_document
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
        if !self.splits() {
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
fn open_sources(cfg: &Config) -> Result<(Vec<Source>, Mixer)> {
    let microphones: &[bool] = match cfg.listen {
        Listen::Pc => &[false],
        Listen::Both => &[false, true],
        Listen::Mic => &[true],
    };
    let input = |&microphone: &bool| Input { rate: 48_000, channels: 2, microphone };
    let front = FrontEnd::new(cfg.silence_rms, &microphones.iter().map(input).collect::<Vec<_>>())?;
    let source = |&microphone: &bool| Source {
        microphone,
        muted: false,
        stream: None,
        failed: None,
        position: 0.0,
    };
    let mixer = Mixer { front, chunks: Vec::new(), film: None };
    Ok((microphones.iter().map(source).collect(), mixer))
}

/// A device that is recorded, and found again when it is unplugged or replaced.
struct Source {
    microphone: bool,
    /// Turned off by the user. The device is really let go of.
    muted: bool,
    stream: Option<Stream>,
    /// When it was last tried in vain.
    failed: Option<Instant>,
    /// Recorded time up to which its sound has been passed on.
    position: f64,
}

impl Source {
    fn close(&mut self) {
        (self.stream, self.failed) = (None, None);
    }

    fn is_idle(&self) -> bool {
        self.stream.as_ref().is_none_or(|s| s.idle)
    }

    /// Takes in what the device has, waiting up to `wait` milliseconds for it.
    fn record(&mut self, n: usize, wait: u32, mixer: &mut Mixer, clock: &Clock, emit: &Emit) {
        if self.muted || self.failed.is_some_and(|at| at.elapsed() < RETRY) {
            return std::thread::sleep(Duration::from_millis(wait.into()));
        }
        match self.try_record(n, wait, mixer, clock) {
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

    fn try_record(&mut self, n: usize, wait: u32, mixer: &mut Mixer, clock: &Clock) -> Result<()> {
        if self.stream.as_mut().is_some_and(|s| s.device_changed()) {
            tracing::info!("The default audio device changed");
            self.stream = None;
        }
        let stream = match &mut self.stream {
            Some(s) => s,
            None => {
                let s = Stream::open(self.microphone)?;
                mixer.set_format(n, s.rate, s.channels)?;
                self.stream.insert(s)
            }
        };
        let (rate, channels) = (stream.rate as f64, stream.channels);
        stream.read(wait, |samples, taken| {
            let frames = samples.len() / channels;
            // Where this belongs, by the clock that the pictures of a video use too.
            let place = taken.and_then(|tick| clock.at(tick));
            let away = place.map_or(0.0, |place| place - self.position);
            let mut skip = 0;
            // More than a few seconds is a device that does not know the time.
            if (JITTER..5.0).contains(&away) {
                mixer.push_silence(n, away);
                self.position += away;
            } else if (-5.0..-JITTER).contains(&away) {
                skip = ((-away * rate) as usize).min(frames);
            }
            mixer.push(n, &samples[skip * channels..])?;
            self.position += (frames - skip) as f64 / rate;
            Ok(())
        })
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
    /// The latest packet.
    bytes: VecDeque<u8>,
    samples: Vec<f32>,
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
            samples: Vec::new(),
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

    /// Hands over each packet of samples, with the tick of its first one if that is known.
    fn read(&mut self, wait: u32, mut take: impl FnMut(&[f32], Option<i64>) -> Result<()>) -> Result<()> {
        if wait > 0 {
            // A timeout is normal when nothing plays. A lost device fails the next call instead.
            self.ready.wait_for_event(wait).ok();
        }
        self.idle = true;
        while self.capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            self.bytes.clear();
            let info = self.capture.read_from_device_to_deque(&mut self.bytes)?;
            if info.flags.data_discontinuity {
                tracing::debug!("Discontinuity at frame {}", info.index);
            }
            self.samples.clear();
            let bytes = self.bytes.make_contiguous().as_chunks().0;
            self.samples.extend(bytes.iter().map(|b| f32::from_le_bytes(*b)));
            self.idle &= self.samples.is_empty();
            take(&self.samples, (!info.flags.timestamp_error).then_some(info.timestamp as i64))?;
        }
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
