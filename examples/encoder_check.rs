//! Tries every video encoder of this PC outside the game: a small window
//! stands in for the game, a viewer in this process receives the stream.
//! Windows only. `encoder_check.exe [seconds per encoder] [one encoder]`; writes one
//! `check_<encoder>.h264` each, playable with ffplay.

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only");
}

#[cfg(windows)]
fn main() {
    windows_only::main()
}

#[cfg(windows)]
mod windows_only {
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use rtc::rtp::codec::h264::H264Packet;
    use rtc::rtp::packetizer::Depacketizer;
    use uma_vdo_ninja::stream::{self, Config, State};
    use uma_vdo_ninja::{capture, encoder, settings};
    use vdoninja::signalserver::SignalServer;
    use vdoninja::webrtc::media_stream::track_remote::TrackRemoteEvent;
    use vdoninja::{Event, Options, TurnMode, VdoNinja, ViewOptions};
    use windows::core::{w, Interface};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const WIDTH: u32 = 1920;
    const HEIGHT: u32 = 1080;

    fn local(host: &str) -> Options {
        Options {
            host: host.to_owned(),
            turn: TurnMode::Disabled,
            stun_servers: vec![],
            include_loopback: true,
            bind_addrs: vec!["127.0.0.1:0".into()],
            ..Default::default()
        }
    }

    #[derive(Default)]
    struct Received {
        h264: Vec<u8>,
        frames: usize,
        bytes: usize,
    }

    async fn watch(sdk: &VdoNinja, id: &str) -> Arc<Mutex<Received>> {
        let received = Arc::new(Mutex::new(Received::default()));
        let mut events = sdk.events();
        let out = received.clone();
        tokio::spawn(async move {
            while let Ok(event) = events.recv().await {
                let Event::Track { track, .. } = event else { continue };
                let out = out.clone();
                tokio::spawn(async move {
                    let mut h264 = H264Packet::default();
                    while let Some(event) = track.poll().await {
                        let TrackRemoteEvent::OnRtpPacket(p) = event else { continue };
                        if p.header.payload_type != 102 {
                            continue;
                        }
                        let mut r = out.lock().unwrap();
                        r.bytes += p.payload.len();
                        r.frames += p.header.marker as usize;
                        if let Ok(nal) = h264.depacketize(&p.payload) {
                            r.h264.extend_from_slice(&nal);
                        }
                    }
                });
            }
        });
        sdk.connect().await.expect("viewer connects");
        sdk.view(id, ViewOptions { audio: false, ..Default::default() }).await.expect("viewer watches");
        received
    }

    struct Window {
        swap_chain: IDXGISwapChain,
        context: ID3D11DeviceContext1,
        target: ID3D11RenderTargetView,
        frame: u32,
    }

    unsafe fn open_window() -> Window {
        let class = WNDCLASSW { lpfnWndProc: Some(def), lpszClassName: w!("EncoderCheck"), ..Default::default() };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EncoderCheck"), w!("Encoder check"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            50, 50, 480, 300, None, None, None, None,
        )
        .expect("window");
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC { Width: WIDTH, Height: HEIGHT, Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..Default::default() },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: hwnd,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: 0,
        };
        let (mut swap_chain, mut device, mut context) = (None, None, None);
        D3D11CreateDeviceAndSwapChain(
            None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION,
            Some(&desc), Some(&mut swap_chain), Some(&mut device), None, Some(&mut context),
        )
        .expect("Direct3D 11");
        let (swap_chain, device) = (swap_chain.unwrap(), device.unwrap());
        let buffer: ID3D11Texture2D = swap_chain.GetBuffer(0).unwrap();
        let mut target = None;
        device.CreateRenderTargetView(&buffer, None, Some(&mut target)).unwrap();
        Window { swap_chain, context: context.unwrap().cast().unwrap(), target: target.unwrap(), frame: 0 }
    }

    unsafe extern "system" fn def(
        hwnd: windows::Win32::Foundation::HWND, msg: u32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        DefWindowProcW(hwnd, msg, w, l)
    }

    impl Window {
        /// Four colour bars (red, green, blue, 50% grey) and a moving white block.
        unsafe fn present(&mut self) {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let bar = (WIDTH / 4) as i32;
            for (i, color) in [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [0.5, 0.5, 0.5, 1.0]].iter().enumerate() {
                let left = i as i32 * bar;
                let rect = windows::Win32::Foundation::RECT { left, top: 0, right: left + bar, bottom: HEIGHT as i32 };
                self.context.ClearView(&self.target, color, Some(&[rect]));
            }
            let x = (self.frame * 8 % (WIDTH - 100)) as i32;
            let rect = windows::Win32::Foundation::RECT { left: x, top: 500, right: x + 100, bottom: 600 };
            self.context.ClearView(&self.target, &[1.0; 4], Some(&[rect]));
            self.frame += 1;
            capture::on_present(self.swap_chain.as_raw(), std::ptr::null_mut::<c_void>());
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0)).ok();
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    pub fn main() {
        let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(5);
        settings::set_value(settings::AUTO_START, false);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(SignalServer::bind("127.0.0.1:0")).unwrap();
        let mut window = unsafe { open_window() };
        let run = |window: &mut Window, time: Duration| {
            let end = Instant::now() + time;
            while Instant::now() < end {
                unsafe { window.present() };
            }
        };
        run(&mut window, Duration::from_secs(2));
        let mut choices = vec![encoder::AUTO.to_owned(), encoder::CPU.to_owned()];
        choices.extend(encoder::cards());
        println!("encoders: {choices:?}");
        if let Some(only) = std::env::args().nth(2) {
            choices.retain(|c| *c == only);
        }
        for choice in choices {
            settings::set_value(settings::ENCODER, &choice);
            let id = stream::new_stream_id();
            let mut config = Config::new(id.clone());
            config.sdk = local(&server.url());
            stream::start(config);
            let start = Instant::now();
            while stream::status().state != State::Live && start.elapsed() < Duration::from_secs(5) {
                run(&mut window, Duration::from_millis(20));
            }
            let viewer = VdoNinja::new(local(&server.url()));
            let watching = runtime.spawn({
                let viewer = viewer.clone();
                async move { watch(&viewer, &id).await }
            });
            run(&mut window, Duration::from_secs(2));
            let received = runtime.block_on(watching).unwrap();
            let before = { let r = received.lock().unwrap(); (r.frames, r.bytes) };
            run(&mut window, Duration::from_secs(seconds));
            let r = received.lock().unwrap();
            println!(
                "{choice}: ran on [{}], {} fps, {} kbps, problem: {:?}",
                encoder::active(),
                (r.frames - before.0) as u64 / seconds,
                (r.bytes - before.1) as u64 * 8 / 1000 / seconds,
                stream::status().error,
            );
            let name: String = choice.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            let _ = std::fs::write(format!("check_{name}.h264"), &r.h264);
            drop(r);
            stream::stop();
            runtime.block_on(viewer.disconnect());
            run(&mut window, Duration::from_secs(1));
        }
        let start = Instant::now();
        stream::shutdown(Duration::from_millis(1500));
        println!("done, shutdown took {:?}", start.elapsed());
        settings::set_value(settings::ENCODER, encoder::AUTO);
    }
}
