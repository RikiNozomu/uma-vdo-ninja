//! Streams a looped H.264 file (Annex B with access unit delimiters, 30 fps)
//! and a tone in place of the game, to look at with a real browser:
//! `ffmpeg -f lavfi -i testsrc2=s=1280x720:r=30 -t 6 -pix_fmt yuv420p -c:v libx264 -bf 0 -g 60 -x264-params aud=1 clip.h264`
//! `cargo run --example fake_game -- clip.h264 STREAMID [local:PORT]`
//! (`local:PORT`: with its own signalling server, for a page with `&wss2=127.0.0.1:PORT`)

use std::time::{Duration, Instant};

use bytes::Bytes;
use uma_vdo_ninja::audio::Encoder;
use uma_vdo_ninja::stream::{self, Config};
use vdoninja::{signalserver::SignalServer, TurnMode};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let clip = std::fs::read(&args[1]).expect("clip");
    let starts: Vec<usize> = clip.windows(5).enumerate().filter(|(_, w)| w[..] == [0, 0, 0, 1, 9]).map(|(i, _)| i).collect();
    let frames: Vec<Bytes> = starts
        .iter()
        .enumerate()
        .map(|(i, &s)| Bytes::copy_from_slice(&clip[s..starts.get(i + 1).copied().unwrap_or(clip.len())]))
        .collect();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut config = Config::new(args[2].clone());
    let mut _server = None;
    if let Some(port) = args.get(3).and_then(|a| a.strip_prefix("local:")) {
        let server = runtime.block_on(SignalServer::bind(&format!("127.0.0.1:{port}"))).unwrap();
        config.sdk.turn = TurnMode::Disabled;
        config.sdk.stun_servers.clear();
        config.sdk.include_loopback = true;
        config.sdk.host = server.url();
        _server = Some(server);
    }
    stream::start(config);
    let mut encoder = Encoder::new().unwrap();
    let start = Instant::now();
    let (mut frame, mut packet, mut next, mut seen) = (0u32, 0u32, 0usize, 0usize);
    loop {
        std::thread::sleep(Duration::from_millis(2));
        let Some(media) = stream::media() else { continue };
        if media.viewers() != seen {
            seen = media.viewers();
            println!("viewers: {seen}, {:?}", stream::status());
        }
        let now = start.elapsed().as_millis() as u32;
        while now / 20 > packet {
            let pcm: Vec<f32> = (0..1920u32).map(|i| ((packet * 960 + i / 2) as f32 * 0.0576).sin() * 0.3).collect();
            media.push_audio(encoder.encode(&pcm).unwrap(), packet * 960);
            packet += 1;
        }
        while now * 30 / 1000 > frame {
            // The clip's only place to restart is its first frame.
            if media.take_keyframe_request() {
                next = 0;
            }
            let data = &frames[next];
            next = (next + 1) % frames.len();
            let key = data.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 5);
            media.push_video(data.clone(), Instant::now(), key);
            frame += 1;
        }
    }
}
