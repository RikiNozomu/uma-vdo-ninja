//! The stream itself: one controller thread owns the connection to VDO.Ninja
//! and takes start / stop commands; the encoders push finished frames in.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::{broadcast, mpsc};
use vdoninja::{Event, Options, PublishOptions, VdoNinja};

use crate::audio;
use crate::fanout::FanOut;

/// Time for the viewers to be told goodbye.
const GOODBYE: Duration = Duration::from_millis(1200);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Starting,
    Live,
    Reconnecting,
    Stopping,
}

#[derive(Clone, Default, Debug)]
pub struct Status {
    pub state: State,
    /// Why the last stream ended, or what is wrong with this one.
    pub error: String,
}

/// What a running stream sends to its viewers.
pub struct Media {
    video: Arc<FanOut>,
    audio: Arc<FanOut>,
    epoch: Instant,
}

enum Command {
    Start(Config),
    Stop,
    Fail(String),
}

pub struct Config {
    pub stream_id: String,
    pub sdk: Options,
    /// `video/H264` in the plugin; the tests also use VP8.
    pub video_codec: &'static str,
}

impl Config {
    pub fn new(stream_id: String) -> Self {
        Self {
            stream_id,
            sdk: Options {
                label: Some("Umamusume".to_owned()),
                // Keep trying for as long as the user leaves the stream on.
                max_reconnect_attempts: u32::MAX,
                ..Default::default()
            },
            video_codec: "video/H264",
        }
    }
}

static STATUS: Mutex<Status> = Mutex::new(Status { state: State::Idle, error: String::new() });
static CHANGED: Condvar = Condvar::new();
static MEDIA: Mutex<Option<Arc<Media>>> = Mutex::new(None);
static CLOSING: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn status() -> Status {
    lock(&STATUS).clone()
}

fn set_state(state: State) {
    lock(&STATUS).state = state;
    CHANGED.notify_all();
}

fn set_error(error: impl Into<String>) {
    lock(&STATUS).error = error.into();
}

/// The running stream, if any.
pub fn media() -> Option<Arc<Media>> {
    lock(&MEDIA).clone()
}

/// The link for viewers.
pub fn view_url(stream_id: &str) -> String {
    format!("https://vdo.ninja/?view={stream_id}")
}

pub fn new_stream_id() -> String {
    vdoninja::core::generate_stream_id()
}

/// IDs that go into the link as they are (settings.txt can be edited by hand).
pub fn valid_stream_id(id: &str) -> bool {
    (6..=49).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn send(command: Command) {
    static COMMANDS: OnceLock<Option<mpsc::UnboundedSender<Command>>> = OnceLock::new();
    let commands = COMMANDS.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded_channel();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("uma-vdo-ninja")
            .enable_all()
            .build();
        match runtime {
            Ok(runtime) => std::thread::Builder::new()
                .name("uma-vdo-ninja".to_owned())
                .spawn(move || runtime.block_on(control(rx)))
                .ok()
                .map(|_| tx),
            Err(_) => None,
        }
    });
    let sent = commands.as_ref().is_some_and(|c| c.send(command).is_ok());
    if !sent {
        set_error("the network thread is not running");
        set_state(State::Idle);
    }
}

/// Starts a stream, replacing the running one.
pub fn start(config: Config) {
    if CLOSING.load(Ordering::Acquire) {
        return;
    }
    set_error("");
    set_state(State::Starting);
    send(Command::Start(config));
}

pub fn stop() {
    if status().state != State::Idle {
        set_state(State::Stopping);
        send(Command::Stop);
    }
}

/// Ends the stream because the picture cannot be made.
pub fn fail(error: String) {
    send(Command::Fail(error));
}

/// The game is closing: says goodbye to the viewers, waits at most `limit`,
/// and lets no stream start again.
pub fn shutdown(limit: Duration) {
    CLOSING.store(true, Ordering::Release);
    stop();
    let guard = lock(&STATUS);
    let _ = CHANGED.wait_timeout_while(guard, limit, |s| s.state != State::Idle);
}

async fn next_event(events: &mut Option<broadcast::Receiver<Event>>) -> Option<Event> {
    let Some(rx) = events else { return std::future::pending().await };
    loop {
        match rx.recv().await {
            Ok(e) => return Some(e),
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

async fn close(sdk: &mut Option<VdoNinja>) {
    lock(&MEDIA).take();
    audio::stop(CLOSING.load(Ordering::Acquire));
    if let Some(sdk) = sdk.take() {
        let _ = tokio::time::timeout(GOODBYE, sdk.disconnect()).await;
    }
}

async fn control(mut commands: mpsc::UnboundedReceiver<Command>) {
    let mut sdk: Option<VdoNinja> = None;
    let mut events: Option<broadcast::Receiver<Event>> = None;
    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { return };
                // A click made meanwhile overrules this one.
                events = None;
                close(&mut sdk).await;
                match command {
                    Command::Start(config) if commands.is_empty() => {
                        let new = VdoNinja::new(config.sdk.clone());
                        let rx = new.events();
                        let result = tokio::select! {
                            r = open(&new, &config) => Some(r),
                            // Stop pressed while connecting.
                            _ = async { while commands.is_empty() { tokio::time::sleep(Duration::from_millis(50)).await } } => None,
                        };
                        sdk = Some(new);
                        match result {
                            Some(Ok(media)) => {
                                *lock(&MEDIA) = Some(Arc::new(media));
                                events = Some(rx);
                                audio::start();
                                if commands.is_empty() {
                                    set_state(State::Live);
                                }
                            }
                            Some(Err(e)) => {
                                close(&mut sdk).await;
                                set_error(e);
                                if commands.is_empty() {
                                    set_state(State::Idle);
                                }
                            }
                            None => {}
                        }
                    }
                    Command::Start(_) => {}
                    Command::Stop => if commands.is_empty() { set_state(State::Idle) },
                    Command::Fail(e) => {
                        set_error(e);
                        if commands.is_empty() { set_state(State::Idle) }
                    }
                }
            }
            event = next_event(&mut events) => match event {
                Some(Event::Reconnecting { .. }) => set_state(State::Reconnecting),
                Some(Event::Reconnected) => {
                    set_error("");
                    set_state(State::Live);
                }
                Some(Event::Alert { message, .. }) => set_error(format!("VDO.Ninja: {message}")),
                Some(Event::ReconnectFailed) | None => {
                    events = None;
                    close(&mut sdk).await;
                    set_error("the connection to VDO.Ninja was lost");
                    set_state(State::Idle);
                }
                _ => {}
            },
        }
    }
}

async fn open(sdk: &VdoNinja, config: &Config) -> Result<Media, String> {
    let video = FanOut::new(config.video_codec, "game", "video")?;
    let audio = FanOut::new("audio/opus", "game", "audio")?;
    sdk.connect().await.map_err(|e| format!("cannot reach VDO.Ninja: {e}"))?;
    let options = PublishOptions { stream_id: Some(config.stream_id.clone()), ..Default::default() };
    sdk.publish(vec![video.clone(), audio.clone()], options).await.map_err(|e| format!("cannot publish: {e}"))?;
    Ok(Media { video, audio, epoch: Instant::now() })
}

impl Media {
    /// Nobody watching = nothing to encode.
    pub fn viewers(&self) -> usize {
        self.video.viewers().max(self.audio.viewers())
    }

    pub fn wants_video(&self) -> bool {
        self.video.viewers() > 0
    }

    pub fn wants_audio(&self) -> bool {
        self.audio.viewers() > 0
    }

    pub fn take_keyframe_request(&self) -> bool {
        self.video.take_keyframe_request()
    }

    /// `at`: when the game showed the frame.
    pub fn push_video(&self, data: Bytes, at: Instant, keyframe: bool) {
        self.video.push(data, self.clock(at, 90_000), keyframe);
    }

    /// `timestamp` in samples on `audio_clock`'s scale.
    pub fn push_audio(&self, packet: Bytes, timestamp: u32) {
        self.audio.push(packet, timestamp, true);
    }

    pub fn audio_clock(&self, at: Instant) -> u32 {
        self.clock(at, 48_000)
    }

    /// Picture and sound share one clock, so they stay together.
    fn clock(&self, at: Instant, rate: u128) -> u32 {
        (at.saturating_duration_since(self.epoch).as_micros() * rate / 1_000_000) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_links() {
        let (a, b) = (new_stream_id(), new_stream_id());
        assert!(valid_stream_id(&a) && a != b, "{a} {b}");
        assert_eq!(view_url("abc123"), "https://vdo.ninja/?view=abc123");
        for bad in ["", "short", "has space", "a&room=x1", "ไทยไทย"] {
            assert!(!valid_stream_id(bad), "{bad}");
        }
    }
}
