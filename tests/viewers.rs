//! A stream over real WebRTC connections, with the SDK's own signalling
//! server and viewers in this process.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use uma_vdo_ninja::stream::{self, Config, State};
use vdoninja::signalserver::SignalServer;
use vdoninja::webrtc::media_stream::track_remote::TrackRemoteEvent;
use vdoninja::{Event, Options, TurnMode, VdoNinja, ViewOptions};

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

struct Viewer {
    sdk: VdoNinja,
    packets: Arc<AtomicUsize>,
    keyframes: Arc<AtomicUsize>,
}

async fn watch(host: &str) -> Viewer {
    let sdk = VdoNinja::new(local(host));
    let mut events = sdk.events();
    let packets = Arc::new(AtomicUsize::new(0));
    let keyframes = Arc::new(AtomicUsize::new(0));
    let (p, k) = (packets.clone(), keyframes.clone());
    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            let Event::Track { track, .. } = event else { continue };
            let (p, k) = (p.clone(), k.clone());
            tokio::spawn(async move {
                let mut last: Option<u16> = None;
                while let Some(event) = track.poll().await {
                    let TrackRemoteEvent::OnRtpPacket(packet) = event else { continue };
                    let n = packet.header.sequence_number;
                    if let Some(l) = last {
                        assert_eq!(n, l.wrapping_add(1), "a hole in the numbering");
                    }
                    last = Some(n);
                    if packet.header.payload_type == 102 && packet.payload[0] == 0x65 {
                        k.fetch_add(1, Ordering::SeqCst);
                    }
                    p.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    sdk.connect().await.unwrap();
    sdk.view("gamestream", ViewOptions::default()).await.unwrap();
    Viewer { sdk, packets, keyframes }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(15), "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn several_viewers_come_and_go() {
    let server = SignalServer::bind("127.0.0.1:0").await.unwrap();
    let mut config = Config::new("gamestream".into());
    config.sdk = local(&server.url());
    stream::start(config);
    until("live", || stream::status().state == State::Live).await;
    let media = stream::media().unwrap();
    assert_eq!(media.viewers(), 0);

    // The "encoder": keyframes only when asked for one.
    let feed = media.clone();
    let feeder = tokio::spawn(async move {
        for i in 0u64.. {
            let key = feed.take_keyframe_request();
            let nal = if key { 0x65 } else { 0x41 };
            feed.push_video(Bytes::from([&[0, 0, 0, 1, nal][..], &[7u8; 900]].concat()), Instant::now(), key);
            feed.push_audio(Bytes::from_static(&[0xfc, 1, 2, 3]), (i * 960) as u32);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    let a = watch(&server.url()).await;
    let b = watch(&server.url()).await;
    until("two viewers", || media.viewers() == 2).await;
    until("packets for both", || a.packets.load(Ordering::SeqCst) > 100 && b.packets.load(Ordering::SeqCst) > 100).await;
    let c = watch(&server.url()).await;
    until("packets for a late one", || c.packets.load(Ordering::SeqCst) > 50).await;
    for v in [&a, &b, &c] {
        until("a keyframe", || v.keyframes.load(Ordering::SeqCst) > 0).await;
    }

    // One leaves: the others go on.
    b.sdk.disconnect().await;
    until("two left", || media.viewers() == 2).await;
    let before = (a.packets.load(Ordering::SeqCst), c.packets.load(Ordering::SeqCst));
    until("still served", || a.packets.load(Ordering::SeqCst) > before.0 + 50 && c.packets.load(Ordering::SeqCst) > before.1 + 50).await;

    // The game closes: viewers are told, and nothing starts again.
    let mut events = a.sdk.events();
    let start = Instant::now();
    tokio::task::spawn_blocking(|| stream::shutdown(Duration::from_millis(1500))).await.unwrap();
    println!("shutdown took {:?}", start.elapsed());
    assert_eq!(stream::status().state, State::Idle);
    assert!(stream::media().is_none());
    let bye = tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(events.recv().await, Ok(Event::Bye { .. } | Event::PeerDisconnected { .. })) {}
    });
    assert!(bye.await.is_ok(), "viewers hear that the stream ended");
    stream::start(Config::new("gamestream".into()));
    assert_eq!(stream::status().state, State::Idle);
    feeder.abort();
}
