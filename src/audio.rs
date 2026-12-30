//! The game's sound: the CRI mixer's master bus, Opus-encoded.
//!
//! Only the game is heard (no Discord, no music player). One callback per bus:
//! uma-replay-studio's sound dump (a diagnostic) uses the same one.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::Bytes;
use unsafe_libopus as opus;

use crate::stream;

const CHANNELS: usize = 2;
/// 20 ms at 48 kHz.
const FRAME: usize = 960;
const BITRATE: i32 = 160_000;
/// Sound missing for longer than this moves the clock on (0.2 s).
const GAP: i32 = 9_600;
/// The mixer never pauses this long once it runs.
const SILENT: Duration = Duration::from_secs(3);

type Pcm = (Vec<f32>, Instant);
/// The mixer is delivering (for the menu).
static HEARING: AtomicBool = AtomicBool::new(false);
static SINK: Mutex<Option<SyncSender<Pcm>>> = Mutex::new(None);

pub struct Encoder(*mut opus::OpusEncoder);
// Owned by one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new() -> Option<Self> {
        let mut error = 0;
        let e = unsafe { opus::opus_encoder_create(48_000, CHANNELS as i32, opus::OPUS_APPLICATION_AUDIO, &mut error) };
        if e.is_null() || error != opus::OPUS_OK {
            return None;
        }
        unsafe { opus::opus_encoder_ctl!(e, opus::OPUS_SET_BITRATE_REQUEST, BITRATE) };
        Some(Self(e))
    }

    /// `pcm`: one frame of interleaved stereo.
    pub fn encode(&mut self, pcm: &[f32]) -> Option<Bytes> {
        debug_assert_eq!(pcm.len(), FRAME * CHANNELS);
        let mut out = [0u8; 1275];
        let n = unsafe { opus::opus_encode_float(self.0, pcm.as_ptr(), FRAME as i32, out.as_mut_ptr(), out.len() as i32) };
        (n > 0).then(|| Bytes::copy_from_slice(&out[..n as usize]))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { opus::opus_encoder_destroy(self.0) }
    }
}

/// CRI's mixer thread: one buffer per channel (format 0 = 16-bit, 1 = float).
unsafe extern "C" fn on_pcm(_obj: *mut c_void, format: i32, channels: i32, samples: i32, data: *mut *mut c_void) {
    if data.is_null() || channels <= 0 || samples <= 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let Ok(sink) = SINK.try_lock() else { return };
        let Some(tx) = sink.as_ref() else { return };
        let mut pcm = Vec::with_capacity(samples as usize * CHANNELS);
        for i in 0..samples as usize {
            for c in 0..CHANNELS {
                // A mono bus is doubled; beyond stereo only the front pair is sent.
                let buffer = *data.add(c.min(channels as usize - 1));
                pcm.push(match format {
                    0 => *(buffer as *const i16).add(i) as f32 / 32_768.0,
                    _ => (*(buffer as *const f32).add(i)).clamp(-1.0, 1.0),
                });
            }
        }
        let _ = tx.try_send((pcm, Instant::now()));
    });
}

/// Where the next packet belongs: straight after the last one, unless the
/// sound stopped for a while.
fn next_timestamp(expected: Option<u32>, clock: u32) -> u32 {
    match expected {
        Some(e) if (clock.wrapping_sub(e) as i32) < GAP => e,
        _ => clock,
    }
}

fn encode(rx: Receiver<Pcm>) {
    let Some(mut encoder) = Encoder::new() else { return };
    let mut pending: Vec<f32> = Vec::new();
    let mut expected: Option<u32> = None;
    // shortcut: assumes the mixer runs at 48 kHz (measured in this game), resample if a build differs.
    loop {
        let (pcm, at) = match rx.recv_timeout(SILENT) {
            Ok(chunk) => {
                HEARING.store(true, Ordering::Relaxed);
                chunk
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                // Asked before the game had set up its sound, or someone else
                // took the callback: ask again.
                HEARING.store(false, Ordering::Relaxed);
                hook(true);
                continue;
            }
        };
        let Some(media) = stream::media().filter(|m| m.wants_audio()) else {
            pending.clear();
            expected = None;
            continue;
        };
        pending.extend_from_slice(&pcm);
        while pending.len() >= FRAME * CHANNELS {
            let timestamp = next_timestamp(expected, media.audio_clock(at));
            if let Some(packet) = encoder.encode(&pending[..FRAME * CHANNELS]) {
                media.push_audio(packet, timestamp);
            }
            expected = Some(timestamp.wrapping_add(FRAME as u32));
            pending.drain(..FRAME * CHANNELS);
        }
    }
}

type Filter = unsafe extern "C" fn(*mut c_void, i32, i32, i32, *mut *mut c_void);
type SetFilter = unsafe extern "C" fn(i32, Option<Filter>, Option<Filter>, *mut c_void);

#[cfg(windows)]
fn set_filter() -> Option<SetFilter> {
    let module = crate::sys::module("cri_ware_unity.dll")?;
    let f = crate::sys::export(module, "criAtomExAsr_SetBusFilterCallback")?;
    Some(unsafe { std::mem::transmute::<usize, SetFilter>(f) })
}

#[cfg(not(windows))]
fn set_filter() -> Option<SetFilter> {
    None
}

fn hook(on: bool) {
    let Some(set) = set_filter() else { return };
    unsafe { set(0, None, on.then_some(on_pcm as Filter), std::ptr::null_mut()) };
}

pub fn hearing() -> bool {
    HEARING.load(Ordering::Relaxed)
}

/// Listens to the game's mixer; keeps trying while the game is not ready.
pub fn start() {
    HEARING.store(false, Ordering::Relaxed);
    let (tx, rx) = sync_channel(64);
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    let _ = std::thread::Builder::new().name("uma-vdo-ninja audio".to_owned()).spawn(move || encode(rx));
    hook(true);
}

/// `closing`: the game is shutting down, its sound system may be gone already.
pub fn stop(closing: bool) {
    let was_on = SINK.lock().unwrap_or_else(|e| e.into_inner()).take().is_some();
    // Not under the lock: CRI may wait here for a callback that is running.
    if was_on && !closing {
        hook(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_follow_each_other_and_jump_over_silence() {
        assert_eq!(next_timestamp(None, 500), 500);
        assert_eq!(next_timestamp(Some(1_000), 900), 1_000);
        assert_eq!(next_timestamp(Some(1_000), 5_000), 1_000);
        assert_eq!(next_timestamp(Some(1_000), 96_000), 96_000);
        assert_eq!(next_timestamp(Some(u32::MAX - 10), 20), u32::MAX - 10);
    }

    #[test]
    fn opus_round_trip() {
        let mut encoder = Encoder::new().unwrap();
        let tone = |n: usize| (n as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5;
        let mut error = 0;
        let decoder = unsafe { opus::opus_decoder_create(48_000, 2, &mut error) };
        let mut energy = 0.0;
        for f in 0..20 {
            let pcm: Vec<f32> = (0..FRAME * 2).map(|i| tone(f * FRAME + i / 2)).collect();
            let packet = encoder.encode(&pcm).unwrap();
            let mut out = vec![0f32; FRAME * 2];
            let n = unsafe { opus::opus_decode_float(&mut *decoder, packet.as_ptr(), packet.len() as i32, out.as_mut_ptr(), FRAME as i32, 0) };
            assert_eq!(n, FRAME as i32);
            energy = out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32;
        }
        unsafe { opus::opus_decoder_destroy(decoder) };
        assert!((energy - 0.125).abs() < 0.02, "{energy}");
    }
}
