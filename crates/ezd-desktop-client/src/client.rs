//! Client session: connect to an `ezd-host`, decode the video and publish the newest picture.
//!
//! The receive loop stays in a dedicated thread with its own Tokio runtime. Decoded frames go
//! into a one-slot mailbox; the window thread takes the newest frame when it redraws. This keeps
//! the "one frame in flight" design of the protocol without blocking the receive loop.

use crate::audio::{AudioPlayer, client_audio_caps};
use crate::{Args, UserEvent};
use anyhow::{Context, Result};
use ezd_client_core::{
    ClientConfig, ClientHandle, ClientHandler, Flow, HandlerError, HandlerResult, now_us,
    run_client,
};
use ezd_fake_client::wifi::{WifiOptions, connect_wifi};
use ezd_ffmpeg::{Decoder, FfmpegError};
use ezd_link::Link;
use ezd_proto::{
    AudioConfig, AudioPacket, AudioVolume, ClientCaps, ClientPrefs, Codec, DecoderCaps,
    DisplayInfo, InputStatus, StreamConfig, StreamReport, VideoFrame,
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use winit::event_loop::EventLoopProxy;

/// The latest decoded picture, replaced as soon as a newer one arrives.
pub type FrameSlot = Arc<std::sync::Mutex<Option<ezd_ffmpeg::DecodedFrame>>>;

#[derive(Debug, thiserror::Error)]
enum SessionError {
    #[error(transparent)]
    Ffmpeg(#[from] FfmpegError),
}

fn boxed(e: impl Into<SessionError>) -> HandlerError {
    Box::new(e.into())
}

enum DecodeCmd {
    Open(Box<Decoder>),
    Config(Vec<u8>),
    Frame {
        data: Vec<u8>,
        frame_id: i64,
        capture_us: u64,
        keyframe: bool,
    },
}

struct Handler {
    decode_tx: mpsc::Sender<DecodeCmd>,
    proxy: EventLoopProxy<UserEvent>,
    handle: ClientHandle,
    audio: Option<AudioPlayer>,
    volume: AudioVolume,
}

fn decode_worker(
    rx: mpsc::Receiver<DecodeCmd>,
    frames: FrameSlot,
    handle: ClientHandle,
    proxy: EventLoopProxy<UserEvent>,
) {
    let mut decoder: Option<Decoder> = None;
    let mut decoded: u64 = 0;
    let mut keyframe_requested = false;
    let mut batch: VecDeque<DecodeCmd> = VecDeque::with_capacity(8);

    while let Ok(first) = rx.recv() {
        batch.push_back(first);
        while let Ok(next) = rx.try_recv() {
            batch.push_back(next);
        }

        // If a newer keyframe is already queued (with no Open/Config after it), skip stale
        // frames before that keyframe so latency snaps straight to the latest picture.
        let last_kf = batch
            .iter()
            .rposition(|c| matches!(c, DecodeCmd::Frame { keyframe: true, .. }));
        if let Some(kf_idx) = last_kf {
            let mut skipped = 0u32;
            let mut filtered = VecDeque::with_capacity(batch.len());
            for (i, cmd) in batch.drain(..).enumerate() {
                if i < kf_idx && matches!(cmd, DecodeCmd::Frame { .. }) {
                    skipped += 1;
                } else {
                    filtered.push_back(cmd);
                }
            }
            if skipped > 0 {
                handle.report_dropped(skipped);
                tracing::debug!(skipped, "skipped stale queued frames to latest keyframe");
            }
            batch = filtered;
        }

        let mut latest_picture = None;
        while let Some(cmd) = batch.pop_front() {
            match cmd {
                DecodeCmd::Open(d) => {
                    decoder = Some(*d);
                    keyframe_requested = false;
                }
                DecodeCmd::Config(data) => {
                    if let Some(d) = decoder.as_mut()
                        && let Err(e) = d.push_config(&data)
                    {
                        tracing::warn!("codec config push failed: {e}");
                    }
                }
                DecodeCmd::Frame {
                    data,
                    frame_id,
                    capture_us,
                    keyframe,
                } => {
                    if keyframe {
                        keyframe_requested = false;
                    }
                    let Some(d) = decoder.as_mut() else {
                        continue;
                    };
                    let started = Instant::now();
                    match d.decode(&data, frame_id) {
                        Ok(pictures) => {
                            let decode_us = started.elapsed().as_micros() as u32;
                            if let Some(picture) = pictures.into_iter().last() {
                                handle.report_decoded(decode_us, capture_us, now_us());
                                decoded += 1;
                                if decoded == 1 {
                                    tracing::info!(
                                        width = picture.width,
                                        height = picture.height,
                                        "first frame decoded"
                                    );
                                }
                                latest_picture = Some(picture);
                            }
                        }
                        Err(e) => {
                            tracing::warn!(frame = frame_id, "decode failed: {e}");
                            handle.report_dropped(1);
                            if !keyframe_requested {
                                keyframe_requested = true;
                                handle.request_keyframe();
                            }
                        }
                    }
                }
            }
        }

        if let Some(picture) = latest_picture {
            if let Ok(mut slot) = frames.lock() {
                *slot = Some(picture);
            }
            let _ = proxy.send_event(UserEvent::FrameReady);
        }
    }
}

impl ClientHandler for Handler {
    fn on_stream_config(&mut self, cfg: &StreamConfig) -> HandlerResult {
        let decoder = Decoder::new(cfg.codec).map_err(boxed)?;
        tracing::info!(
            ?cfg.codec,
            width = cfg.width,
            height = cfg.height,
            refresh_hz = cfg.refresh_mhz as f64 / 1000.0,
            bitrate_kbps = cfg.bitrate_kbps,
            "decoder opened"
        );
        let _ = self.decode_tx.send(DecodeCmd::Open(Box::new(decoder)));
        Ok(Flow::Continue)
    }

    fn on_stream_report(&mut self, report: &StreamReport) {
        let encoder = report
            .attempts
            .iter()
            .rev()
            .find(|a| a.ok)
            .map(|a| a.encoder.as_str())
            .unwrap_or("unknown");
        tracing::info!(
            encoder,
            rate_mode = report.rate.rate_mode().name(),
            quality = report.rate.quality,
            target_kbps = report.rate.target_kbps,
            max_kbps = report.rate.max_kbps,
            applied_quality = report.applied_quality,
            "host stream report"
        );
    }

    fn on_codec_config(&mut self, frame: VideoFrame) -> HandlerResult {
        let _ = self.decode_tx.send(DecodeCmd::Config(frame.data));
        Ok(Flow::Continue)
    }

    fn on_video_frame(&mut self, frame: VideoFrame, _received_us: u64) -> HandlerResult {
        let keyframe = frame.is_keyframe();
        let _ = self.decode_tx.send(DecodeCmd::Frame {
            data: frame.data,
            frame_id: frame.frame_id as i64,
            capture_us: frame.capture_us,
            keyframe,
        });
        Ok(Flow::Continue)
    }

    fn on_cursor_shape(&mut self, _shape: &ezd_proto::CursorShape) {
        let _ = self.proxy.send_event(UserEvent::Cursor);
    }

    fn on_cursor_state(&mut self, _state: &ezd_proto::CursorState) {
        let _ = self.proxy.send_event(UserEvent::Cursor);
    }

    fn on_input_status(&mut self, status: &InputStatus) {
        if status.caps & InputStatus::KEYS == 0 {
            tracing::warn!(
                caps = status.caps,
                note = %status.note,
                "host keyboard input unavailable"
            );
        } else {
            tracing::info!(caps = status.caps, note = %status.note, "host input ready");
        }
        let _ = self.proxy.send_event(UserEvent::InputStatus);
    }

    fn on_audio_config(&mut self, cfg: &AudioConfig) {
        self.audio = None;
        let Some(stream) = &cfg.stream else {
            tracing::info!("host stopped audio stream");
            return;
        };
        match AudioPlayer::open(stream) {
            Ok(player) => {
                player.set_volume(self.volume);
                self.handle.set_audio_volume(self.volume);
                self.audio = Some(player);
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not start audio playback");
            }
        }
    }

    fn on_audio_volume(&mut self, volume: AudioVolume) {
        self.volume = volume;
        if let Some(player) = &self.audio {
            player.set_volume(volume);
        }
    }

    fn on_audio_packet(&mut self, pkt: AudioPacket) {
        if let Some(player) = &self.audio {
            player.push_packet(&pkt.data);
        }
    }
}

/// The display and decoder capabilities advertised to the host.
pub fn caps(args: &Args) -> ClientCaps {
    let hz = args.refresh_mhz();
    let decoders = [Codec::H264, Codec::Hevc, Codec::Av1]
        .into_iter()
        .map(|codec| DecoderCaps {
            codec,
            name: "ffmpeg".into(),
            hardware: false,
            low_latency: true,
            max_width: 0,
            max_height: 0,
            max_fps: 0,
        })
        .collect();
    ClientCaps {
        display: DisplayInfo {
            width_px: args.width,
            height_px: args.height,
            density_dpi: args.dpi,
            refresh_rates_mhz: vec![hz],
            current_refresh_mhz: hz,
        },
        decoders,
        // A desktop has no stylus or touch screen; mouse buttons and keys cover the input path.
        stylus: false,
        max_touch_points: 0,
    }
}

/// Opens the link: Wi-Fi (QUIC, paired) when `--wifi` is given, plain TCP otherwise.
async fn connect(args: &Args, timeout_secs: u64, handle: &ClientHandle) -> Result<Link> {
    let deadline = Duration::from_secs(timeout_secs.max(1));
    let started = Instant::now();

    if let Some(addr) = &args.wifi {
        let uri = match &args.uri {
            Some(s) => Some(ezd_link::pair::PairUri::parse(s).context("invalid pairing URI")?),
            None => None,
        };
        let state_dir = args
            .state_dir
            .clone()
            .or_else(|| dirs::config_dir().map(|d| d.join("ezdisplay-desktop-client")))
            .context("no state directory: pass --state-dir")?;
        loop {
            if handle.is_stopped() {
                anyhow::bail!("stopped");
            }
            let remaining = deadline.saturating_sub(started.elapsed());
            let options = WifiOptions {
                addr: addr.parse().ok(),
                pin: args.pin.clone(),
                uri: uri.clone(),
                state_dir: state_dir.clone(),
                device_name: args.name.clone(),
                connect_timeout: remaining.clamp(Duration::from_secs(1), Duration::from_secs(5)),
            };
            match connect_wifi(&options).await {
                Ok((link, outcome)) => {
                    if let Some(host) = outcome.paired_with {
                        tracing::info!(host = %host.name, "paired with host");
                    }
                    return Ok(link);
                }
                Err(_) if handle.is_stopped() => anyhow::bail!("stopped"),
                Err(e) if started.elapsed() < deadline => {
                    tracing::debug!(%e, "Wi-Fi connect failed, retrying");
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    loop {
        if handle.is_stopped() {
            anyhow::bail!("stopped");
        }
        match Link::connect_tcp(args.connect.as_str()).await {
            Ok(link) => return Ok(link),
            Err(e) if started.elapsed() < deadline => {
                tracing::debug!(%e, "connect failed, retrying");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("connecting to {}", args.connect));
            }
        }
    }
}

/// Runs the session until the host disconnects or the window asks us to stop.
pub fn run(
    args: Args,
    handle: ClientHandle,
    frames: FrameSlot,
    proxy: EventLoopProxy<UserEvent>,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building the async runtime")?;
    runtime.block_on(async {
        let (decode_tx, decode_rx) = mpsc::channel();
        let decode_handle = handle.clone();
        let decode_proxy = proxy.clone();
        let decode_thread = std::thread::Builder::new()
            .name("ezd-desktop-decode".into())
            .spawn(move || decode_worker(decode_rx, frames, decode_handle, decode_proxy))
            .context("spawning decode thread")?;

        handle.set_keyboard_attached(true);
        let mut connected_once = false;
        let mut final_result: Result<()> = Ok(());

        loop {
            if handle.is_stopped() {
                break;
            }
            // Give a login-to-desktop handoff (e.g. SDDM -> Plasma Wayland) extra time to come up.
            let timeout_secs = if connected_once {
                args.connect_timeout.max(30)
            } else {
                args.connect_timeout
            };
            let link = match connect(&args, timeout_secs, &handle).await {
                Ok(link) => link,
                Err(_) if handle.is_stopped() => break,
                Err(e) => {
                    final_result = Err(e);
                    break;
                }
            };
            connected_once = true;

            let mut config = ClientConfig::new(args.name.clone(), caps(&args));
            config.audio = Some(client_audio_caps(!args.no_audio));
            config.prefs = ClientPrefs::new(args.codec_pref(), args.quality_pref());
            config.host_silence = Some(Duration::from_secs(5));

            let mut handler = Handler {
                decode_tx: decode_tx.clone(),
                proxy: proxy.clone(),
                handle: handle.clone(),
                audio: None,
                volume: AudioVolume {
                    volume: 1.0,
                    muted: false,
                },
            };
            let outcome = run_client(link, config, &handle, &mut handler).await;
            drop(handler);

            if handle.is_stopped() {
                break;
            }
            match outcome {
                Ok(out) => {
                    tracing::info!(end = ?out.end, "session ended");
                    if args.no_reconnect {
                        break;
                    }
                    tracing::info!("host disconnected; waiting to reconnect");
                }
                Err(e) => {
                    if args.no_reconnect {
                        final_result = Err(e.into());
                        break;
                    }
                    tracing::warn!(%e, "session interrupted; waiting to reconnect");
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        drop(decode_tx);
        let _ = decode_thread.join();
        final_result
    })
}
