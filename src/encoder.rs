//! H.264 encoding through Windows' own encoder interface (Media Foundation):
//! the graphics cards' encoders (AMD, NVIDIA, Intel) and Microsoft's CPU one.
//! Runs on its own thread with its own Direct3D device; the game's device only
//! copies the picture into a shared texture (`capture.rs`).
//!
//! The colour conversion always happens on the game's graphics card. An
//! encoder on that card takes the result directly; one on another card, or the
//! CPU's, gets it through memory.

#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{HANDLE, HMODULE, LUID, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

use crate::{api, h264, settings, stream};

/// MF_SDK_VERSION << 16 | MF_API_VERSION.
const MF_VERSION: u32 = (0x0002 << 16) | MF_API_VERSION;
/// Converted pictures in flight inside an encoder.
const POOL: usize = 8;

/// The settings' name for each kind of choice; a graphics card goes by its own name.
pub const AUTO: &str = "auto";
pub const CPU: &str = "cpu";

/// Graphics cards with an H.264 encoder, by name (filled in the background).
static CARDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The encoder at work, for the menu.
static ACTIVE: Mutex<String> = Mutex::new(String::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn cards() -> Vec<String> {
    lock(&CARDS).clone()
}

pub fn active() -> String {
    lock(&ACTIVE).clone()
}

/// Looks for encoders again (a card can be plugged in or out).
pub fn refresh_cards() {
    std::thread::spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            return;
        }
        let found: Vec<String> =
            adapters().iter().filter(|a| !card_encoders(a).is_empty()).map(|a| name_and_luid(a).0).collect();
        api::info(&format!("H.264 encoders: {found:?} + CPU"));
        *lock(&CARDS) = found;
        let _ = MFShutdown();
    });
}

unsafe fn adapters() -> Vec<IDXGIAdapter1> {
    let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return Vec::new() };
    (0..)
        .map_while(|i| factory.EnumAdapters1(i).ok())
        .filter(|a| a.GetDesc1().is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0))
        .collect()
}

unsafe fn name_and_luid(adapter: &IDXGIAdapter1) -> (String, LUID) {
    let desc = adapter.GetDesc1().unwrap_or_default();
    let end = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
    (String::from_utf16_lossy(&desc.Description[..end]).trim().to_owned(), desc.AdapterLuid)
}

/// The card's own H.264 encoders, best first.
unsafe fn card_encoders(adapter: &IDXGIAdapter1) -> Vec<IMFActivate> {
    let luid = name_and_luid(adapter).1;
    let mut attributes = None;
    if MFCreateAttributes(&mut attributes, 1).is_err() {
        return Vec::new();
    }
    let Some(attributes) = attributes else { return Vec::new() };
    let mut id = [0u8; 8];
    id[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
    id[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
    if attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &id).is_err() {
        return Vec::new();
    }
    let kind = |sub| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0;
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let (input, output) = (kind(MFVideoFormat_NV12), kind(MFVideoFormat_H264));
    if MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &attributes, &mut list, &mut count).is_err()
        || list.is_null()
    {
        return Vec::new();
    }
    let found = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
    CoTaskMemFree(Some(list as *const _));
    found
}

/// A picture of the game waiting in a shared texture.
pub struct Frame {
    pub slot: usize,
    pub at: Instant,
}

pub enum Message {
    Frame(Frame),
    NeedInput,
    HaveOutput,
    Lost(String),
}

/// What the render thread hands over.
pub struct Source {
    pub adapter: IDXGIAdapter1,
    /// Shared handles of the textures the game copies into.
    pub handles: Vec<HANDLE>,
    /// True while a texture waits to be read.
    pub busy: Arc<Vec<AtomicBool>>,
    pub width: u32,
    pub height: u32,
    pub choice: String,
    pub stop: Arc<AtomicBool>,
}
// Handles and a free-threaded factory object, used by one thread after the move.
unsafe impl Send for Source {}

/// The encoder thread. Ends with `stop`; any failure ends the stream with its reason.
pub fn run(source: Source, tx: SyncSender<Message>, rx: Receiver<Message>) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| format!("MFStartup: {e}"))?;
        let result = work(&source, tx, rx);
        let _ = MFShutdown();
        result
    }))
    .unwrap_or_else(|_| Err("panicked".to_owned()));
    lock(&ACTIVE).clear();
    if let Err(e) = result {
        if !source.stop.load(Ordering::Acquire) {
            api::error(&format!("video encoder: {e}"));
            stream::fail(format!("video encoder: {e}"));
        }
    }
}

#[derive(Clone, Copy)]
struct Format {
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
}

unsafe fn work(source: &Source, tx: SyncSender<Message>, rx: Receiver<Message>) -> Result<(), String> {
    let (width, height) =
        h264::output_size(source.width, source.height, settings::get_u32(settings::HEIGHT, 1080, 240..=2160));
    let format = Format {
        width,
        height,
        fps: settings::fps(),
        bitrate: settings::get_u32(settings::BITRATE_KBPS, 6_000, 500..=50_000) * 1000,
    };
    let mut converter = Converter::new(source, format)?;
    let mut encoder = choose(source, &converter, format, &tx)?;
    drop(tx);
    *lock(&ACTIVE) = format!("{} ({}x{} {} fps)", encoder.name, width, height, format.fps);
    api::info(&format!("encoding on {} at {width}x{height}, {} fps, {} kbps", encoder.name, format.fps, format.bitrate / 1000));

    let epoch = Instant::now();
    let mut waiting: Option<Frame> = None;
    let mut credits = 0;
    while !source.stop.load(Ordering::Acquire) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Message::Frame(f)) => {
                // Only the newest picture counts.
                if let Some(old) = waiting.replace(f) {
                    converter.skip(source, old.slot);
                }
            }
            Ok(Message::NeedInput) => credits += 1,
            Ok(Message::HaveOutput) => encoder.collect(epoch)?,
            Ok(Message::Lost(e)) => return Err(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        if credits == 0 && encoder.asynchronous {
            continue;
        }
        let Some(frame) = waiting.take() else { continue };
        let Some(media) = stream::media() else { continue };
        let picture = converter.convert(source, frame.slot)?;
        let sample = encoder.wrap(&converter, picture)?;
        sample
            .SetSampleTime(frame.at.saturating_duration_since(epoch).as_nanos() as i64 / 100)
            .and_then(|_| sample.SetSampleDuration(10_000_000 / format.fps as i64))
            .map_err(|e| format!("sample time: {e}"))?;
        if media.take_keyframe_request() {
            encoder.set(&CODECAPI_AVEncVideoForceKeyFrame, 1u32.into());
        }
        encoder.transform.ProcessInput(0, &sample, 0).map_err(|e| format!("ProcessInput: {e}"))?;
        if encoder.asynchronous {
            credits -= 1;
        } else {
            encoder.collect(epoch)?;
        }
    }
    Ok(())
}

/// The encoder the settings ask for. "Automatic" is the game's own graphics
/// card, else the CPU; a named one that fails is an error the user sees.
unsafe fn choose(source: &Source, converter: &Converter, format: Format, tx: &SyncSender<Message>) -> Result<Encoder, String> {
    let on_card = |adapter: &IDXGIAdapter1, shared: bool| -> Result<Encoder, String> {
        let name = name_and_luid(adapter).0;
        let mut why = format!("{name} has no H.264 encoder");
        for activate in card_encoders(adapter) {
            let device = if shared { Ok(converter.device.clone()) } else { make_device(adapter) };
            match device.and_then(|d| Encoder::on_card(&activate, d, !shared, name.clone(), format, tx.clone())) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    let _ = activate.ShutdownObject();
                    why = format!("{name}: {e}");
                }
            }
        }
        Err(why)
    };
    match source.choice.as_str() {
        CPU => Encoder::on_cpu(format),
        AUTO => on_card(&source.adapter, true).or_else(|e| {
            api::warn(&format!("{e}; using the CPU"));
            Encoder::on_cpu(format)
        }),
        name => {
            let own = name_and_luid(&source.adapter);
            let all = adapters();
            let adapter = all
                .iter()
                .find(|a| name_and_luid(a).0 == name)
                .ok_or_else(|| format!("{name} is not connected; choose another encoder"))?;
            let shared = own.1 == name_and_luid(adapter).1;
            on_card(if shared { &source.adapter } else { adapter }, shared)
        }
    }
}

unsafe fn make_device(adapter: &IDXGIAdapter1) -> Result<ID3D11Device, String> {
    let mut device = None;
    D3D11CreateDevice(
        adapter,
        D3D_DRIVER_TYPE_UNKNOWN,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        None,
    )
    .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
    let device = device.ok_or("no Direct3D device")?;
    // The encoder uses the device from its own threads.
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    Ok(device)
}

unsafe fn nv12(device: &ID3D11Device, format: Format, usage: D3D11_USAGE, bind: u32, cpu: u32) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: format.width,
        Height: format.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut texture = None;
    device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(|e| format!("NV12 texture: {e}"))?;
    texture.ok_or_else(|| "no NV12 texture".to_owned())
}

/// `IDXGIKeyedMutex::AcquireSync` that tells a timeout (a success code) from success.
pub unsafe fn acquire(mutex: &IDXGIKeyedMutex, key: u64, ms: u32) -> bool {
    (Interface::vtable(mutex).AcquireSync)(mutex.as_raw(), key, ms).0 == 0
}

/// The game's picture to the encoder's size and format, on the game's card.
struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_context: ID3D11VideoContext1,
    processor: ID3D11VideoProcessor,
    inputs: Vec<(ID3D11VideoProcessorInputView, IDXGIKeyedMutex)>,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

impl Converter {
    unsafe fn new(source: &Source, format: Format) -> Result<Self, String> {
        let device = make_device(&source.adapter)?;
        let context = device.GetImmediateContext().map_err(|e| format!("context: {e}"))?;
        let video_device: ID3D11VideoDevice = device.cast().map_err(|e| format!("video device: {e}"))?;
        let video_context: ID3D11VideoContext1 = context.cast().map_err(|e| format!("video context: {e}"))?;
        let rate = DXGI_RATIONAL { Numerator: format.fps, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: source.width,
            InputHeight: source.height,
            OutputFrameRate: rate,
            OutputWidth: format.width,
            OutputHeight: format.height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        };
        let enumerator = video_device.CreateVideoProcessorEnumerator(&content).map_err(|e| format!("video processor: {e}"))?;
        let processor = video_device.CreateVideoProcessor(&enumerator, 0).map_err(|e| format!("video processor: {e}"))?;

        let mut inputs = Vec::new();
        for handle in &source.handles {
            let mut texture: Option<ID3D11Texture2D> = None;
            device.OpenSharedResource(*handle, &mut texture).map_err(|e| format!("shared picture: {e}"))?;
            let texture = texture.ok_or("no shared picture")?;
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut view = None;
            video_device
                .CreateVideoProcessorInputView(&texture, &enumerator, &desc, Some(&mut view))
                .map_err(|e| format!("input view: {e}"))?;
            let mutex = texture.cast().map_err(|e| format!("keyed mutex: {e}"))?;
            inputs.push((view.ok_or("no input view")?, mutex));
        }
        let mut outputs = Vec::new();
        for _ in 0..POOL {
            let texture = nv12(&device, format, D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET.0 as u32, 0)?;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut view = None;
            video_device
                .CreateVideoProcessorOutputView(&texture, &enumerator, &desc, Some(&mut view))
                .map_err(|e| format!("output view: {e}"))?;
            outputs.push((texture, view.ok_or("no output view")?));
        }
        // sRGB picture in, HD video colours out (what browsers assume).
        video_context.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        video_context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        video_context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        // No "enhancement" by the driver.
        video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        let whole = |w: u32, h: u32| RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&whole(source.width, source.height)));
        video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&whole(format.width, format.height)));
        Ok(Self { device, context, video_context, processor, inputs, outputs, next: 0 })
    }

    /// Gives a texture back unread.
    unsafe fn skip(&self, source: &Source, slot: usize) {
        let mutex = &self.inputs[slot].1;
        if acquire(mutex, 1, 100) {
            let _ = mutex.ReleaseSync(0);
        }
        source.busy[slot].store(false, Ordering::Release);
    }

    unsafe fn convert(&mut self, source: &Source, slot: usize) -> Result<ID3D11Texture2D, String> {
        let (view, mutex) = &self.inputs[slot];
        if !acquire(mutex, 1, 500) {
            return Err("the game's picture never arrived".to_owned());
        }
        self.next = (self.next + 1) % self.outputs.len();
        let (texture, output) = &self.outputs[self.next];
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(view.clone())),
            ..Default::default()
        };
        let result = self.video_context.VideoProcessorBlt(&self.processor, output, 0, std::slice::from_ref(&stream));
        std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
        let _ = mutex.ReleaseSync(0);
        source.busy[slot].store(false, Ordering::Release);
        result.map_err(|e| format!("VideoProcessorBlt: {e}"))?;
        Ok(texture.clone())
    }
}

/// How the converted picture reaches the encoder.
enum Route {
    /// Same card: as it is.
    Direct,
    /// Another card: read back, written into that card's texture.
    Card { read: Option<ID3D11Texture2D>, write: ID3D11Texture2D, pool: Vec<ID3D11Texture2D>, context: ID3D11DeviceContext, next: usize },
    /// CPU: read back into a memory buffer.
    Memory { read: Option<ID3D11Texture2D> },
}

struct Encoder {
    name: String,
    transform: IMFTransform,
    settings: Option<ICodecAPI>,
    asynchronous: bool,
    route: Route,
    format: Format,
    /// SPS and PPS, when the encoder tells them.
    header: Vec<u8>,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            // Also wakes the thread waiting for its events.
            if let Ok(s) = self.transform.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

impl Encoder {
    unsafe fn on_card(
        activate: &IMFActivate,
        device: ID3D11Device,
        other_card: bool,
        name: String,
        format: Format,
        tx: SyncSender<Message>,
    ) -> Result<Self, String> {
        let transform: IMFTransform = activate.ActivateObject().map_err(|e| format!("cannot open the encoder: {e}"))?;
        let attributes = transform.GetAttributes().map_err(|e| format!("attributes: {e}"))?;
        let asynchronous = attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
        if asynchronous {
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| format!("unlock: {e}"))?;
        }
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(|e| format!("device manager: {e}"))?;
        let manager = manager.ok_or("no device manager")?;
        manager.ResetDevice(&device, token).map_err(|e| format!("device manager: {e}"))?;
        transform
            .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
            .map_err(|e| format!("cannot use the graphics card: {e}"))?;
        let route = if other_card {
            let context = device.GetImmediateContext().map_err(|e| format!("context: {e}"))?;
            let write = nv12(&device, format, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_WRITE.0 as u32)?;
            let pool = (0..POOL)
                .map(|_| nv12(&device, format, D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET.0 as u32, 0))
                .collect::<Result<Vec<_>, _>>()?;
            Route::Card { read: None, write, pool, context, next: 0 }
        } else {
            Route::Direct
        };
        let mut encoder = Self {
            name,
            settings: transform.cast().ok(),
            transform,
            asynchronous,
            route,
            format,
            header: Vec::new(),
        };
        encoder.configure()?;
        if asynchronous {
            let events: IMFMediaEventGenerator = encoder.transform.cast().map_err(|e| format!("events: {e}"))?;
            forward_events(events, tx);
        }
        encoder.begin()?;
        Ok(encoder)
    }

    unsafe fn on_cpu(format: Format) -> Result<Self, String> {
        let transform: IMFTransform = CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Windows' CPU encoder is missing: {e}"))?;
        let mut encoder = Self {
            name: "CPU".to_owned(),
            settings: transform.cast().ok(),
            transform,
            asynchronous: false,
            route: Route::Memory { read: None },
            format,
            header: Vec::new(),
        };
        encoder.configure()?;
        encoder.begin()?;
        Ok(encoder)
    }

    /// Not every encoder knows every setting: a refusal is logged, not fatal.
    unsafe fn set(&self, key: &GUID, value: VARIANT) {
        let Some(s) = &self.settings else { return };
        if let Err(e) = s.SetValue(key, &value) {
            api::info(&format!("{}: setting {key:?} refused: {e}", self.name));
        }
    }

    unsafe fn configure(&mut self) -> Result<(), String> {
        let f = self.format;
        self.set(&CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_CBR.0 as u32).into());
        self.set(&CODECAPI_AVEncCommonMeanBitRate, f.bitrate.into());
        // Two seconds: how long a viewer waits at most after losing packets.
        self.set(&CODECAPI_AVEncMPVGOPSize, (f.fps * 2).into());
        // Browsers cannot show B-frames in a live stream.
        self.set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
        self.set(&CODECAPI_AVLowLatencyMode, true.into());

        let pair = |a: u32, b: u32| ((a as u64) << 32) | b as u64;
        let media_type = |sub: &GUID| -> windows::core::Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, sub)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pair(f.width, f.height))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pair(f.fps, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // Without these the CPU encoder leaves the colours unnamed and some players guess wrong.
            t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            Ok(t)
        };
        let output = media_type(&MFVideoFormat_H264)
            .and_then(|t| {
                t.SetUINT32(&MF_MT_AVG_BITRATE, f.bitrate)?;
                t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
                Ok(t)
            })
            .map_err(|e| format!("output type: {e}"))?;
        self.transform.SetOutputType(0, &output, 0).map_err(|e| format!("{}x{} refused: {e}", f.width, f.height))?;
        let input = media_type(&MFVideoFormat_NV12).map_err(|e| format!("input type: {e}"))?;
        self.transform.SetInputType(0, &input, 0).map_err(|e| format!("input refused: {e}"))?;
        Ok(())
    }

    unsafe fn begin(&mut self) -> Result<(), String> {
        for message in [MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM] {
            self.transform.ProcessMessage(message, 0).map_err(|e| format!("start: {e}"))?;
        }
        self.read_header();
        Ok(())
    }

    unsafe fn read_header(&mut self) {
        let Ok(t) = self.transform.GetOutputCurrentType(0) else { return };
        let Ok(size) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else { return };
        let mut header = vec![0u8; size as usize];
        if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None).is_ok() && header.starts_with(&[0, 0]) {
            self.header = header;
        }
    }

    /// The picture as an input sample.
    unsafe fn wrap(&mut self, converter: &Converter, picture: ID3D11Texture2D) -> Result<IMFSample, String> {
        let format = self.format;
        let read_texture = || nv12(&converter.device, format, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32);
        let size = format.width as usize * format.height as usize * 3 / 2;
        let buffer = match &mut self.route {
            Route::Direct => surface_buffer(&picture),
            Route::Card { read, write, pool, context, next } => {
                if read.is_none() {
                    *read = Some(read_texture()?);
                }
                let read = read.as_ref().expect("just made");
                *next = (*next + 1) % pool.len();
                let mut to = D3D11_MAPPED_SUBRESOURCE::default();
                context.Map(&*write, 0, D3D11_MAP_WRITE, 0, Some(&mut to)).map_err(|e| format!("upload: {e}"))?;
                let result = read_back(&converter.context, &picture, read, format, to.pData as *mut u8, to.RowPitch as usize);
                context.Unmap(&*write, 0);
                result?;
                context.CopyResource(&pool[*next], &*write);
                surface_buffer(&pool[*next])
            }
            Route::Memory { read } => {
                if read.is_none() {
                    *read = Some(read_texture()?);
                }
                let read = read.as_ref().expect("just made");
                let buffer = MFCreateMemoryBuffer(size as u32).map_err(|e| format!("buffer: {e}"))?;
                let mut to = std::ptr::null_mut();
                buffer.Lock(&mut to, None, None).map_err(|e| format!("buffer: {e}"))?;
                let result = read_back(&converter.context, &picture, read, format, to, format.width as usize);
                let _ = buffer.Unlock();
                result?;
                Ok(buffer)
            }
        }
        .map_err(|e| format!("buffer: {e}"))?;
        buffer.SetCurrentLength(size as u32).map_err(|e| format!("buffer: {e}"))?;
        let sample = MFCreateSample().map_err(|e| format!("sample: {e}"))?;
        sample.AddBuffer(&buffer).map_err(|e| format!("sample: {e}"))?;
        Ok(sample)
    }

    /// Takes what the encoder has finished and sends it.
    unsafe fn collect(&mut self, epoch: Instant) -> Result<(), String> {
        loop {
            let info = self.transform.GetOutputStreamInfo(0).map_err(|e| format!("output info: {e}"))?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let own = if info.dwFlags & provides == 0 {
                let sample = MFCreateSample().map_err(|e| format!("sample: {e}"))?;
                let buffer = MFCreateMemoryBuffer(info.cbSize.max(1 << 20)).map_err(|e| format!("buffer: {e}"))?;
                sample.AddBuffer(&buffer).map_err(|e| format!("sample: {e}"))?;
                Some(sample)
            } else {
                None
            };
            let mut output = [MFT_OUTPUT_DATA_BUFFER { pSample: std::mem::ManuallyDrop::new(own), ..Default::default() }];
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, &mut output, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut output[0].pSample);
            std::mem::ManuallyDrop::drop(&mut output[0].pEvents);
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.transform.GetOutputAvailableType(0, 0).map_err(|e| format!("new output type: {e}"))?;
                    self.transform.SetOutputType(0, &t, 0).map_err(|e| format!("new output type: {e}"))?;
                    self.read_header();
                    if self.asynchronous {
                        return Ok(());
                    }
                    continue;
                }
                Err(e) => return Err(format!("ProcessOutput: {e}")),
            }
            if let Some(sample) = sample {
                self.send(&sample, epoch)?;
            }
            // An asynchronous encoder announces each output on its own.
            if self.asynchronous {
                return Ok(());
            }
        }
    }

    unsafe fn send(&mut self, sample: &IMFSample, epoch: Instant) -> Result<(), String> {
        let buffer = sample.ConvertToContiguousBuffer().map_err(|e| format!("output: {e}"))?;
        let (mut data, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut data, None, Some(&mut length)).map_err(|e| format!("output: {e}"))?;
        let bytes = Bytes::copy_from_slice(std::slice::from_raw_parts(data, length as usize));
        let _ = buffer.Unlock();
        if self.header.is_empty() {
            self.read_header();
        }
        let (bytes, keyframe) = h264::prepare(bytes, &self.header);
        let at = epoch + Duration::from_nanos(sample.GetSampleTime().unwrap_or(0).max(0) as u64 * 100);
        if let Some(media) = stream::media() {
            media.push_video(bytes, at, keyframe);
        }
        Ok(())
    }
}

unsafe fn surface_buffer(texture: &ID3D11Texture2D) -> windows::core::Result<IMFMediaBuffer> {
    MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)
}

/// NV12 from the graphics card to memory: the brightness plane, then the colour one.
unsafe fn read_back(
    context: &ID3D11DeviceContext,
    picture: &ID3D11Texture2D,
    read: &ID3D11Texture2D,
    format: Format,
    to: *mut u8,
    to_pitch: usize,
) -> Result<(), String> {
    context.CopyResource(read, picture);
    let mut from = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(read, 0, D3D11_MAP_READ, 0, Some(&mut from)).map_err(|e| format!("read back: {e}"))?;
    let (width, rows) = (format.width as usize, format.height as usize * 3 / 2);
    for row in 0..rows {
        let line = (from.pData as *const u8).add(row * from.RowPitch as usize);
        std::ptr::copy_nonoverlapping(line, to.add(row * to_pitch), width);
    }
    context.Unmap(read, 0);
    Ok(())
}

/// Turns an asynchronous encoder's events into messages; ends when the encoder is shut down.
fn forward_events(events: IMFMediaEventGenerator, tx: SyncSender<Message>) {
    struct Events(IMFMediaEventGenerator);
    // Asynchronous encoders are free-threaded by contract.
    unsafe impl Send for Events {}
    let events = Events(events);
    std::thread::spawn(move || {
        let events = events;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            loop {
                let message = match events.0.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) {
                    Ok(e) => {
                        let kind = e.GetType().unwrap_or(0) as i32;
                        if let Some(error) = e.GetStatus().ok().filter(|s| s.is_err()) {
                            Message::Lost(format!("the encoder stopped: {error:?}"))
                        } else if kind == METransformNeedInput.0 {
                            Message::NeedInput
                        } else if kind == METransformHaveOutput.0 {
                            Message::HaveOutput
                        } else {
                            continue;
                        }
                    }
                    Err(e) => Message::Lost(format!("the encoder stopped: {e}")),
                };
                let last = matches!(message, Message::Lost(_));
                if tx.send(message).is_err() || last {
                    return;
                }
            }
        }
    });
}
