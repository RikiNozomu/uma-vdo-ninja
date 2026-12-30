//! One encoded track sent to any number of viewers.
//!
//! The SDK gives the same `TrackLocal` to every viewer's peer connection, but
//! webrtc-rs' own tracks remember only the last one bound (the SDK's demo is
//! limited to one viewer for that reason). `FanOut` keeps one sender task per
//! viewer. A viewer that cannot keep up loses frames until the next keyframe
//! and never slows the others down.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rtc::media_stream::{
    MediaStreamId, MediaStreamTrack, MediaStreamTrackId, MediaStreamTrackState, MediaTrackCapabilities,
    MediaTrackConstraints, MediaTrackSettings,
};
use rtc::rtp::packetizer::Payloader;
use rtc::rtp::{Header, Packet};
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use rtc::rtp_transceiver::{RtpStreamId, SSRC};
use tokio::sync::mpsc;
use webrtc::error::{Error, Result};
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalContext, TrackLocalEvent};
use webrtc::media_stream::Track;
use webrtc::runtime::Receiver;

/// Payload bytes per packet (1200-byte packets, 12-byte RTP header).
const MAX_PAYLOAD: usize = 1188;
/// Frames waiting for one viewer before it starts losing them.
const QUEUE: usize = 30;
/// Pause between the keyframes made for a new viewer.
const JOIN_KEYFRAMES: Duration = Duration::from_millis(400);

struct Viewer {
    frames: mpsc::Sender<Arc<Vec<Packet>>>,
    needs_keyframe: bool,
}

pub struct FanOut {
    /// Describes the track; never bound itself.
    template: TrackLocalStaticRTP,
    video: bool,
    ssrc: SSRC,
    payload_type: u8,
    payloader: Mutex<Box<dyn Payloader>>,
    viewers: Mutex<Vec<Viewer>>,
    keyframe_wanted: Arc<AtomicBool>,
}

impl FanOut {
    /// `mime`: a codec the SDK knows (`video/H264`, `video/VP8`, `audio/opus`).
    pub fn new(mime: &str, stream: &str, track: &str) -> std::result::Result<Arc<Self>, String> {
        // The SDK's helper knows its payload types and picks an SSRC.
        let sample = vdoninja::media::SampleTrack::new(mime, stream, track).map_err(|e| e.to_string())?;
        let video = sample.kind == RtpCodecKind::Video;
        let codec = RTCRtpCodec {
            mime_type: mime.to_owned(),
            clock_rate: if video { 90_000 } else { 48_000 },
            channels: if video { 0 } else { 2 },
            ..Default::default()
        };
        let payloader = codec.payloader().map_err(|e| e.to_string())?;
        let template = TrackLocalStaticRTP::new(MediaStreamTrack::new(
            stream.to_owned(),
            track.to_owned(),
            track.to_owned(),
            sample.kind,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(sample.ssrc), ..Default::default() },
                codec,
                ..Default::default()
            }],
        ));
        Ok(Arc::new(Self {
            template,
            video,
            ssrc: sample.ssrc,
            payload_type: sample.payload_type,
            payloader: Mutex::new(payloader),
            viewers: Mutex::new(Vec::new()),
            keyframe_wanted: Arc::new(AtomicBool::new(false)),
        }))
    }

    pub fn viewers(&self) -> usize {
        let mut viewers = lock(&self.viewers);
        viewers.retain(|v| !v.frames.is_closed());
        viewers.len()
    }

    /// True once after a viewer joined or lost frames.
    pub fn take_keyframe_request(&self) -> bool {
        self.keyframe_wanted.swap(false, Ordering::AcqRel)
    }

    /// Sends one encoded frame (Annex B for H.264) to every viewer. Never waits.
    pub fn push(&self, data: Bytes, timestamp: u32, keyframe: bool) {
        let Ok(payloads) = lock(&self.payloader).payload(MAX_PAYLOAD, &data) else { return };
        let last = payloads.len().saturating_sub(1);
        let packets: Vec<Packet> = payloads
            .into_iter()
            .enumerate()
            .map(|(i, payload)| Packet {
                header: Header {
                    version: 2,
                    marker: self.video && i == last,
                    payload_type: self.payload_type,
                    timestamp,
                    ssrc: self.ssrc,
                    ..Default::default()
                },
                payload,
            })
            .collect();
        if packets.is_empty() {
            return;
        }
        let packets = Arc::new(packets);
        lock(&self.viewers).retain_mut(|v| {
            if v.needs_keyframe && !keyframe {
                return !v.frames.is_closed();
            }
            match v.frames.try_send(packets.clone()) {
                Ok(()) => v.needs_keyframe = false,
                Err(mpsc::error::TrySendError::Closed(_)) => return false,
                Err(mpsc::error::TrySendError::Full(_)) if self.video => {
                    v.needs_keyframe = true;
                    self.keyframe_wanted.store(true, Ordering::Release);
                }
                Err(mpsc::error::TrySendError::Full(_)) => {}
            }
            true
        });
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Until the viewer leaves (its event channel closes) or its connection does.
async fn serve(out: TrackLocalStaticRTP, mut frames: mpsc::Receiver<Arc<Vec<Packet>>>) {
    // Each viewer has its own numbering, so dropped frames leave no gap.
    let mut sequence: u16 = 0;
    loop {
        let packets = tokio::select! {
            event = out.poll() => match event {
                Some(_) => continue,
                None => return,
            },
            packets = frames.recv() => match packets {
                Some(p) => p,
                None => return,
            },
        };
        for packet in packets.iter() {
            let mut packet = packet.clone();
            packet.header.sequence_number = sequence;
            sequence = sequence.wrapping_add(1);
            if out.write_rtp(packet).await.is_err() {
                return;
            }
        }
    }
}

#[async_trait::async_trait]
impl Track for FanOut {
    async fn stream_id(&self) -> MediaStreamId {
        self.template.stream_id().await
    }
    async fn track_id(&self) -> MediaStreamTrackId {
        self.template.track_id().await
    }
    async fn label(&self) -> String {
        self.template.label().await
    }
    async fn kind(&self) -> RtpCodecKind {
        self.template.kind().await
    }
    async fn rid(&self, ssrc: SSRC) -> Option<RtpStreamId> {
        self.template.rid(ssrc).await
    }
    async fn codec(&self, ssrc: SSRC) -> Option<RTCRtpCodec> {
        self.template.codec(ssrc).await
    }
    async fn ssrcs(&self) -> Vec<SSRC> {
        self.template.ssrcs().await
    }
    async fn enabled(&self) -> bool {
        self.template.enabled().await
    }
    async fn set_enabled(&self, enabled: bool) {
        self.template.set_enabled(enabled).await
    }
    async fn muted(&self) -> bool {
        self.template.muted().await
    }
    async fn set_muted(&self, muted: bool) {
        self.template.set_muted(muted).await
    }
    async fn ready_state(&self) -> MediaStreamTrackState {
        self.template.ready_state().await
    }
    async fn stop(&self) {
        self.template.stop().await
    }
    async fn get_capabilities(&self) -> MediaTrackCapabilities {
        self.template.get_capabilities().await
    }
    async fn get_constraints(&self) -> MediaTrackConstraints {
        self.template.get_constraints().await
    }
    async fn get_settings(&self) -> MediaTrackSettings {
        self.template.get_settings().await
    }
    async fn apply_constraints(&self, constraints: Option<MediaTrackConstraints>) {
        self.template.apply_constraints(constraints).await
    }
    async fn codings(&self) -> Vec<RTCRtpEncodingParameters> {
        self.template.codings().await
    }
    async fn add_coding(&self, coding: RTCRtpEncodingParameters) {
        self.template.add_coding(coding).await
    }
}

#[async_trait::async_trait]
impl TrackLocal for FanOut {
    async fn track(&self) -> MediaStreamTrack {
        self.template.track().await
    }

    async fn bind(&self, ctx: TrackLocalContext, events: Receiver<TrackLocalEvent>) {
        let out = TrackLocalStaticRTP::new(self.template.track().await);
        out.bind(ctx, events).await;
        let (tx, rx) = mpsc::channel(QUEUE);
        lock(&self.viewers).push(Viewer { frames: tx, needs_keyframe: self.video });
        tokio::spawn(serve(out, rx));
        if self.video {
            // Frames sent before the viewer has answered are lost, and nothing
            // here tells when it has: ask a few times instead of once.
            let wanted = self.keyframe_wanted.clone();
            tokio::spawn(async move {
                for _ in 0..4 {
                    wanted.store(true, Ordering::Release);
                    tokio::time::sleep(JOIN_KEYFRAMES).await;
                }
            });
        }
    }

    /// Does not say which viewer: `serve` notices by its closed event channel.
    async fn unbind(&self) {}

    async fn write_rtp(&self, _packet: Packet) -> Result<()> {
        Err(Error::Other("use FanOut::push".to_owned()))
    }

    async fn write_rtcp(&self, _packets: Vec<Box<dyn rtc::rtcp::Packet>>) -> Result<()> {
        Err(Error::Other("not supported".to_owned()))
    }

    async fn poll(&self) -> Option<TrackLocalEvent> {
        None
    }
}
