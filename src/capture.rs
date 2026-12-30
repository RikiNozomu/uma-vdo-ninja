//! Takes the game's picture from Hachimi's present callback (render thread,
//! just before IDXGISwapChain::Present) for the encoder thread.
//!
//! Hachimi's own menu is drawn after the callbacks, so it is never in the
//! stream. Other plugins' overlays are, when their DLL is loaded before ours.
//!
//! Rules: nothing at all while nobody watches, never waits for the encoder (a
//! late picture is skipped), no back-buffer reference kept between frames.

#![cfg(windows)]

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

use crate::encoder::{self, acquire, Frame, Message, Source};
use crate::{settings, stream};

const SLOTS: usize = 3;

struct State {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    source: (u32, u32, DXGI_FORMAT),
    settings: u32,
    slots: Vec<(ID3D11Texture2D, IDXGIKeyedMutex)>,
    busy: Arc<Vec<AtomicBool>>,
    frames: SyncSender<Message>,
    stop: Arc<AtomicBool>,
    interval: Duration,
    due: Instant,
}

// Only touched from the render thread, behind the mutex.
unsafe impl Send for State {}

impl Drop for State {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Bumped when the menu changes how the picture is made.
static SETTINGS: AtomicU32 = AtomicU32::new(0);

pub fn settings_changed() {
    SETTINGS.fetch_add(1, Ordering::Relaxed);
}

/// Registered with `hachimi_register_present_callback`.
pub unsafe extern "C" fn on_present(swap_chain: *mut c_void, _userdata: *mut c_void) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        crate::first_frame();
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if swap_chain.is_null() || !stream::media().is_some_and(|m| m.wants_video()) {
            *state = None;
            return;
        }
        if let Err(e) = capture(swap_chain, &mut state) {
            *state = None;
            stream::fail(e);
        }
    }));
    if result.is_err() {
        stream::fail("the picture could not be taken".to_owned());
    }
}

unsafe fn capture(swap_chain: *mut c_void, state: &mut Option<State>) -> Result<(), String> {
    let now = Instant::now();
    if state.as_ref().is_some_and(|s| now + Duration::from_millis(2) < s.due) {
        return Ok(());
    }
    // Borrowed: the swap chain belongs to the game, so no Release on drop.
    let swap_chain = ManuallyDrop::new(IDXGISwapChain::from_raw(swap_chain));
    let device: ID3D11Device = swap_chain.GetDevice().map_err(|e| format!("the game does not use Direct3D 11: {e}"))?;
    let back_buffer: ID3D11Texture2D = swap_chain.GetBuffer(0).map_err(|e| format!("GetBuffer: {e}"))?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    back_buffer.GetDesc(&mut desc);
    if desc.Width < 16 || desc.Height < 16 {
        return Ok(());
    }
    let source = (desc.Width, desc.Height, desc.Format);
    let settings = SETTINGS.load(Ordering::Relaxed);
    if !state.as_ref().is_some_and(|s| s.device == device && s.source == source && s.settings == settings) {
        *state = None;
        *state = Some(open(device, source, settings, now)?);
    }
    let Some(s) = state.as_mut() else { return Ok(()) };
    s.due = if now > s.due + s.interval { now + s.interval } else { s.due + s.interval };

    let Some(slot) = (0..SLOTS).find(|i| !s.busy[*i].load(Ordering::Acquire)) else { return Ok(()) };
    let (texture, mutex) = &s.slots[slot];
    if !acquire(mutex, 0, 0) {
        return Ok(());
    }
    if desc.SampleDesc.Count > 1 {
        s.context.ResolveSubresource(texture, 0, &back_buffer, 0, shared_format(desc.Format)?);
    } else {
        s.context.CopyResource(texture, &back_buffer);
    }
    mutex.ReleaseSync(1).map_err(|e| format!("ReleaseSync: {e}"))?;
    s.busy[slot].store(true, Ordering::Release);
    // Full or closed: the encoder is starting or ending; it reports its own errors.
    if s.frames.try_send(Message::Frame(Frame { slot, at: now })).is_err() && acquire(mutex, 1, 0) {
        let _ = mutex.ReleaseSync(0);
        s.busy[slot].store(false, Ordering::Release);
    }
    Ok(())
}

/// A copy keeps the bytes: sRGB formats are read as plain ones, as the screen shows them.
fn shared_format(format: DXGI_FORMAT) -> Result<DXGI_FORMAT, String> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => Ok(DXGI_FORMAT_R8G8B8A8_UNORM),
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => Ok(DXGI_FORMAT_B8G8R8A8_UNORM),
        DXGI_FORMAT_R10G10B10A2_UNORM => Ok(format),
        other => Err(format!("unsupported picture format {}", other.0)),
    }
}

unsafe fn open(device: ID3D11Device, source: (u32, u32, DXGI_FORMAT), settings: u32, now: Instant) -> Result<State, String> {
    let (width, height, format) = source;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: shared_format(format)?,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32,
    };
    let (mut slots, mut handles) = (Vec::new(), Vec::new());
    for _ in 0..SLOTS {
        let mut texture = None;
        device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(|e| format!("shared texture: {e}"))?;
        let texture = texture.ok_or("no shared texture")?;
        let shared = texture.cast::<IDXGIResource>().and_then(|r| r.GetSharedHandle());
        handles.push(shared.map_err(|e| format!("shared texture: {e}"))?);
        let mutex = texture.cast().map_err(|e| format!("keyed mutex: {e}"))?;
        slots.push((texture, mutex));
    }
    let adapter = device
        .cast::<IDXGIDevice>()
        .and_then(|d| d.GetAdapter())
        .and_then(|a| a.cast::<IDXGIAdapter1>())
        .map_err(|e| format!("graphics card: {e}"))?;
    let context = device.GetImmediateContext().map_err(|e| format!("context: {e}"))?;
    let busy: Arc<Vec<AtomicBool>> = Arc::new((0..SLOTS).map(|_| AtomicBool::new(false)).collect());
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = sync_channel(64);
    let job = Source {
        adapter,
        handles,
        busy: busy.clone(),
        width,
        height,
        choice: settings::get_string(settings::ENCODER).unwrap_or_else(|| encoder::AUTO.to_owned()),
        stop: stop.clone(),
    };
    let events = tx.clone();
    std::thread::Builder::new()
        .name("uma-vdo-ninja video".to_owned())
        .spawn(move || encoder::run(job, events, rx))
        .map_err(|e| format!("encoder thread: {e}"))?;
    let interval = Duration::from_secs(1) / settings::fps();
    Ok(State { device, context, source, settings, slots, busy, frames: tx, stop, interval, due: now })
}
