//! Embedded ezdisplay host controller powered by `ezd-host-service`.
//!
//! Runs `HostService` on a dedicated background Tokio runtime thread so the GUI stays completely
//! responsive while exposing this PC's virtual display over TCP (Direct Ethernet / LAN), encrypted
//! Wi-Fi (QUIC with PIN/QR pairing), and optional USB/ADB.

use crate::config::{CodecChoice, HostAudioChoice, HostConfig, Quality};
use eframe::egui;
use ezd_host_service::{
    AdbMode, AoaMode, AudioChoice, CodecChoice as HostCodecChoice, HostEvent, HostService,
    HostStatus, LinkChoice, PenChoice, QualityChoice, ServiceConfig, SourceKind, WifiConfig,
    WifiInfo,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Active Wi-Fi pairing prompt displayed in the Host tab.
#[derive(Debug, Clone)]
pub struct PairingPrompt {
    pub pin: String,
    pub uri: String,
    pub fingerprint: String,
}

/// Snapshot of the embedded host service state for rendering in the UI.
#[derive(Debug, Clone)]
pub struct HostSnapshot {
    pub running: bool,
    pub busy: bool,
    pub status: HostStatus,
    pub listen_addr: Option<SocketAddr>,
    pub wifi_info: Option<WifiInfo>,
    pub pairing: Option<PairingPrompt>,
    pub last_error: Option<String>,
    pub local_ips: Vec<String>,
}

impl Default for HostSnapshot {
    fn default() -> Self {
        Self {
            running: false,
            busy: false,
            status: HostStatus::Stopped,
            listen_addr: None,
            wifi_info: None,
            pairing: None,
            last_error: None,
            local_ips: detect_local_ipv4s(),
        }
    }
}

enum HostCmd {
    Start(Box<ServiceConfig>, Option<egui::Context>),
    Stop,
    OpenPairing,
    ClosePairing,
    DisconnectClient,
    RefreshIps,
    Shutdown,
}

/// Thread-safe handle to the embedded host service.
#[derive(Clone)]
pub struct HostController {
    tx: mpsc::Sender<HostCmd>,
    state: Arc<Mutex<HostSnapshot>>,
}

impl HostController {
    /// Spawns the background Tokio host thread (idle until [`start`](Self::start) is called).
    pub fn new(logs: Arc<Mutex<Vec<String>>>) -> Self {
        let state = Arc::new(Mutex::new(HostSnapshot::default()));
        let (tx, rx) = mpsc::channel::<HostCmd>();

        let thread_state = state.clone();
        let _ = std::thread::Builder::new()
            .name("ezd-host-rt".into())
            .spawn(move || host_thread(rx, thread_state, logs));

        Self { tx, state }
    }

    /// Starts hosting with `cfg`.
    pub fn start(&self, cfg: &HostConfig, ctx: Option<egui::Context>) {
        let svc_cfg = match build_service_config(cfg) {
            Ok(c) => c,
            Err(e) => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.last_error = Some(e);
                return;
            }
        };
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.busy = true;
            st.last_error = None;
        }
        let _ = self.tx.send(HostCmd::Start(Box::new(svc_cfg), ctx));
    }

    /// Cleanly stops the running host service (restoring audio and removing virtual displays).
    pub fn stop(&self) {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running && !st.busy {
                return;
            }
            st.busy = true;
        }
        let _ = self.tx.send(HostCmd::Stop);
    }

    /// Opens a 5-minute Wi-Fi pairing window with a fresh 6-digit PIN.
    pub fn open_pairing(&self) {
        let _ = self.tx.send(HostCmd::OpenPairing);
    }

    /// Closes an active Wi-Fi pairing window.
    pub fn close_pairing(&self) {
        let _ = self.tx.send(HostCmd::ClosePairing);
    }

    /// Disconnects the currently streaming client while keeping the host listening.
    pub fn disconnect_client(&self) {
        let _ = self.tx.send(HostCmd::DisconnectClient);
    }

    /// Refreshes the list of local LAN/Ethernet IPv4 addresses shown to the user.
    pub fn refresh_ips(&self) {
        let _ = self.tx.send(HostCmd::RefreshIps);
    }

    /// Shuts down the background host thread cleanly on app exit.
    pub fn shutdown(&self) {
        let _ = self.tx.send(HostCmd::Shutdown);
    }

    /// Returns a snapshot of the current host state.
    pub fn snapshot(&self) -> HostSnapshot {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Converts the UI's [`HostConfig`] into an [`ezd_host_service::ServiceConfig`].
pub fn build_service_config(cfg: &HostConfig) -> Result<ServiceConfig, String> {
    let listen: SocketAddr = cfg
        .listen
        .trim()
        .parse()
        .map_err(|e| format!("Invalid listen address '{}': {e}", cfg.listen.trim()))?;

    let wifi = if cfg.wifi_enabled {
        let wifi_listen = SocketAddr::new(listen.ip(), listen.port());
        Some(WifiConfig {
            listen: wifi_listen,
            ..WifiConfig::default()
        })
    } else {
        None
    };

    let audio = match cfg.audio {
        HostAudioChoice::Auto => AudioChoice::Auto,
        HostAudioChoice::Pcm => AudioChoice::Pcm,
        HostAudioChoice::Opus => AudioChoice::Opus,
        HostAudioChoice::Off => AudioChoice::Off,
    };

    let codec = match cfg.codec {
        CodecChoice::Auto => HostCodecChoice::Auto,
        CodecChoice::H264 => HostCodecChoice::H264,
        CodecChoice::Hevc => HostCodecChoice::Hevc,
        CodecChoice::Av1 => HostCodecChoice::Av1,
    };

    let quality = match cfg.quality {
        Quality::Normal => QualityChoice::Normal,
        Quality::High => QualityChoice::High,
        Quality::Lossless => QualityChoice::Lossless,
    };

    let source = if cfg.synthetic {
        SourceKind::Synthetic
    } else {
        SourceKind::Virtual
    };

    Ok(ServiceConfig {
        listen,
        source,
        adb: if cfg.usb_adb {
            AdbMode::Auto
        } else {
            AdbMode::Off
        },
        aoa: AoaMode::Off,
        // Keep `LinkChoice::Usb` for TCP listeners so direct Ethernet / LAN TCP gets the full
        // 80 Mbit/s ceiling and High/Lossless quality modes.
        link: LinkChoice::Usb,
        max_refresh_mhz: cfg.max_refresh_hz.clamp(30, 240) * 1000,
        video_window: cfg.video_window.clamp(1, 8),
        input: cfg.input,
        pen_mode: PenChoice::Mouse,
        audio,
        codec,
        quality,
        wifi,
        ..ServiceConfig::default()
    })
}

fn push_host_log(logs: &Arc<Mutex<Vec<String>>>, tag: &str, msg: impl AsRef<str>) {
    let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
    l.push(format!("{tag} {}", msg.as_ref()));
    if l.len() > 200 {
        let excess = l.len() - 200;
        l.drain(..excess);
    }
}

fn request_repaint(ctx: &Option<egui::Context>) {
    if let Some(c) = ctx {
        c.request_repaint();
    }
}

fn host_thread(
    rx: mpsc::Receiver<HostCmd>,
    state: Arc<Mutex<HostSnapshot>>,
    logs: Arc<Mutex<Vec<String>>>,
) {
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_error = Some("Failed to build Tokio runtime for host service.".into());
        st.busy = false;
        return;
    };

    let mut active_service: Option<HostService> = None;
    let mut active_cfg: Option<ServiceConfig> = None;
    let mut watcher_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut ui_ctx: Option<egui::Context> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            HostCmd::Start(svc_cfg, ctx) => {
                if ctx.is_some() {
                    ui_ctx = ctx;
                }
                // Stop any previously running service cleanly before starting a new one.
                if let Some(svc) = active_service.take() {
                    for t in watcher_tasks.drain(..) {
                        t.abort();
                    }
                    rt.block_on(svc.stop());
                }

                let listen = svc_cfg.listen;
                let wifi_on = svc_cfg.wifi.is_some();
                let saved_cfg = (*svc_cfg).clone();
                match HostService::start(rt.handle(), *svc_cfg) {
                    Ok(svc) => {
                        let bound_addr = svc.local_addr().unwrap_or(listen);
                        active_cfg = Some(saved_cfg);
                        let mut status_rx = svc.status();
                        let mut events_rx = svc.events();
                        let mut wifi_rx = svc.wifi();
                        let initial_status = status_rx.borrow().clone();
                        let initial_wifi = wifi_rx.borrow().clone();

                        {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.running = true;
                            st.busy = false;
                            st.status = initial_status;
                            st.listen_addr = Some(bound_addr);
                            st.wifi_info = initial_wifi;
                            st.pairing = None;
                            st.last_error = None;
                            st.local_ips = detect_local_ipv4s();
                        }
                        push_host_log(
                            &logs,
                            "[host]",
                            format!(
                                "Host started on TCP {bound_addr}{}",
                                if wifi_on { " + Wi-Fi (QUIC)" } else { "" }
                            ),
                        );
                        request_repaint(&ui_ctx);

                        // Watch status updates (Waiting / Streaming / live stats / Error).
                        let st_status = state.clone();
                        let ctx_status = ui_ctx.clone();
                        watcher_tasks.push(rt.spawn(async move {
                            while status_rx.changed().await.is_ok() {
                                let cur = status_rx.borrow_and_update().clone();
                                {
                                    let mut st =
                                        st_status.lock().unwrap_or_else(|e| e.into_inner());
                                    st.status = cur;
                                }
                                request_repaint(&ctx_status);
                            }
                        }));

                        // Watch Wi-Fi info updates (pairing open/closed).
                        let st_wifi = state.clone();
                        let ctx_wifi = ui_ctx.clone();
                        watcher_tasks.push(rt.spawn(async move {
                            while wifi_rx.changed().await.is_ok() {
                                let cur = wifi_rx.borrow_and_update().clone();
                                {
                                    let mut st = st_wifi.lock().unwrap_or_else(|e| e.into_inner());
                                    st.wifi_info = cur;
                                }
                                request_repaint(&ctx_wifi);
                            }
                        }));

                        // Watch one-off HostEvents for Activity log & pairing PIN/URI.
                        let st_ev = state.clone();
                        let logs_ev = logs.clone();
                        let ctx_ev = ui_ctx.clone();
                        watcher_tasks.push(rt.spawn(async move {
                            loop {
                                match events_rx.recv().await {
                                    Ok(HostEvent::Listening(addr)) => {
                                        {
                                            let mut st =
                                                st_ev.lock().unwrap_or_else(|e| e.into_inner());
                                            st.listen_addr = Some(addr);
                                        }
                                        push_host_log(
                                            &logs_ev,
                                            "[host]",
                                            format!("Listening on {addr}"),
                                        );
                                    }
                                    Ok(HostEvent::ClientConnected(peer)) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[host]",
                                            format!("Client connected from {peer}"),
                                        );
                                    }
                                    Ok(HostEvent::SourceFailed(e)) => {
                                        let msg = format!("Virtual display source failed: {e}");
                                        {
                                            let mut st =
                                                st_ev.lock().unwrap_or_else(|e| e.into_inner());
                                            st.last_error = Some(msg.clone());
                                        }
                                        push_host_log(&logs_ev, "[error]", msg);
                                    }
                                    Ok(HostEvent::SessionEnded(Ok(summary))) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[host]",
                                            format!(
                                                "Session ended ({} frames sent, end: {:?})",
                                                summary.frames_sent, summary.end
                                            ),
                                        );
                                    }
                                    Ok(HostEvent::SessionEnded(Err(e))) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[error]",
                                            format!("Host session error: {e}"),
                                        );
                                    }
                                    Ok(HostEvent::PairingOpen {
                                        pin,
                                        uri,
                                        fingerprint,
                                        ..
                                    }) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[host]",
                                            format!("Wi-Fi pairing open — PIN: {pin}"),
                                        );
                                        let mut st =
                                            st_ev.lock().unwrap_or_else(|e| e.into_inner());
                                        st.pairing = Some(PairingPrompt {
                                            pin,
                                            uri,
                                            fingerprint,
                                        });
                                    }
                                    Ok(HostEvent::PairingClosed { reason }) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[host]",
                                            format!("Wi-Fi pairing closed ({reason:?})"),
                                        );
                                        let mut st =
                                            st_ev.lock().unwrap_or_else(|e| e.into_inner());
                                        st.pairing = None;
                                    }
                                    Ok(HostEvent::Paired { device }) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[host]",
                                            format!("Paired new device: {device}"),
                                        );
                                    }
                                    Ok(HostEvent::PairingFailed { peer, reason }) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[error]",
                                            format!("Pairing failed from {peer}: {reason}"),
                                        );
                                    }
                                    Ok(HostEvent::SessionRefused { peer, why }) => {
                                        push_host_log(
                                            &logs_ev,
                                            "[host]",
                                            format!("Refused Wi-Fi client {peer}: {why:?}"),
                                        );
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                        continue;
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                }
                                request_repaint(&ctx_ev);
                            }
                        }));

                        active_service = Some(svc);
                    }
                    Err(e) => {
                        let msg = format!("Could not start host: {e}");
                        {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.running = false;
                            st.busy = false;
                            st.status = HostStatus::Error(e);
                            st.last_error = Some(msg.clone());
                        }
                        push_host_log(&logs, "[error]", msg);
                        request_repaint(&ui_ctx);
                    }
                }
            }
            HostCmd::Stop => {
                if let Some(svc) = active_service.take() {
                    for t in watcher_tasks.drain(..) {
                        t.abort();
                    }
                    rt.block_on(svc.stop());
                    push_host_log(&logs, "[host]", "Host stopped.");
                }
                {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.running = false;
                    st.busy = false;
                    st.status = HostStatus::Stopped;
                    st.listen_addr = None;
                    st.wifi_info = None;
                    st.pairing = None;
                }
                request_repaint(&ui_ctx);
            }
            HostCmd::OpenPairing => {
                if let Some(svc) = active_service.as_ref()
                    && svc.open_pairing().is_none()
                {
                    push_host_log(
                        &logs,
                        "[error]",
                        "Enable Wi-Fi (QUIC) listener to pair devices.",
                    );
                }
            }
            HostCmd::ClosePairing => {
                if let Some(svc) = active_service.as_ref() {
                    svc.close_pairing();
                }
            }
            HostCmd::DisconnectClient => {
                if let (Some(svc), Some(cfg)) = (active_service.as_ref(), active_cfg.as_ref()) {
                    svc.apply(cfg.clone(), true);
                    push_host_log(&logs, "[host]", "Disconnected active client.");
                }
            }
            HostCmd::RefreshIps => {
                let ips = detect_local_ipv4s();
                {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.local_ips = ips;
                }
                request_repaint(&ui_ctx);
            }
            HostCmd::Shutdown => {
                if let Some(svc) = active_service.take() {
                    for t in watcher_tasks.drain(..) {
                        t.abort();
                    }
                    let _ = rt.block_on(tokio::time::timeout(Duration::from_secs(3), svc.stop()));
                }
                break;
            }
        }
    }
}

/// Discovers non-loopback local IPv4 addresses (prioritizing direct Ethernet `10.42.0.x` / LAN)
/// so the Host tab can display ready-to-copy `ip:port` addresses.
pub fn detect_local_ipv4s() -> Vec<String> {
    let mut ips = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("ip")
            .args(["-4", "-o", "addr", "show", "scope", "global"])
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let mut tokens = line.split_whitespace();
                let _idx = tokens.next();
                let iface = tokens.next().unwrap_or("");
                if iface.starts_with("docker")
                    || iface.starts_with("br-")
                    || iface.starts_with("virbr")
                    || iface.starts_with("veth")
                {
                    continue;
                }
                while let Some(tok) = tokens.next() {
                    if tok == "inet"
                        && let Some(cidr) = tokens.next()
                    {
                        let ip = cidr.split('/').next().unwrap_or(cidr);
                        if ip.parse::<Ipv4Addr>().is_ok() && !ips.iter().any(|x| x == ip) {
                            ips.push(ip.to_string());
                        }
                    }
                }
            }
        }
    }

    // Cross-platform fallback: ask the OS routing table for our primary outbound IPv4.
    if ips.is_empty()
        && let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
        && sock.connect("1.1.1.1:80").is_ok()
        && let Ok(addr) = sock.local_addr()
        && let IpAddr::V4(v4) = addr.ip()
        && !v4.is_loopback()
    {
        ips.push(v4.to_string());
    }

    // Prefer direct Ethernet (`10.42.0.x` / `10.x`) first, then `192.168.x`, then others.
    ips.sort_by_key(|ip| {
        let rank = if ip.starts_with("10.42.") {
            0
        } else if ip.starts_with("10.") {
            1
        } else if ip.starts_with("192.168.") {
            2
        } else {
            3
        };
        (rank, ip.clone())
    });
    ips
}

#[cfg(test)]
mod tests {
    use super::{HostController, build_service_config};
    use crate::config::{HostAudioChoice, HostConfig};
    use ezd_client_core::{
        ClientConfig, ClientHandle, ClientHandler, Flow, HandlerResult, run_client,
    };
    use ezd_host_service::{AdbMode, HostStatus, LinkChoice, SourceKind};
    use ezd_link::Link;
    use ezd_proto::{ClientCaps, Codec, DecoderCaps, DisplayInfo, StreamConfig, VideoFrame};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn builds_valid_default_host_service_config() {
        let cfg = HostConfig::default();
        let svc = build_service_config(&cfg).unwrap();
        assert_eq!(svc.listen.to_string(), "0.0.0.0:27183");
        assert_eq!(svc.link, LinkChoice::Usb);
        assert_eq!(svc.max_refresh_mhz, 144_000);
        assert_eq!(svc.video_window, 2);
        assert_eq!(svc.source, SourceKind::Virtual);
        assert_eq!(svc.adb, AdbMode::Off);
        assert!(svc.wifi.is_some());
    }

    #[test]
    fn embedded_host_streams_frames_to_client_and_stops_cleanly() {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let ctrl = HostController::new(logs);
        let cfg = HostConfig {
            listen: "127.0.0.1:0".into(),
            wifi_enabled: false,
            usb_adb: false,
            audio: HostAudioChoice::Off,
            input: false,
            synthetic: true,
            ..HostConfig::default()
        };
        ctrl.start(&cfg, None);

        // Wait for the embedded host to bind its ephemeral TCP port.
        let deadline = Instant::now() + Duration::from_secs(5);
        let addr = loop {
            let snap = ctrl.snapshot();
            if let Some(a) = snap.listen_addr
                && snap.running
            {
                break a;
            }
            assert!(
                Instant::now() < deadline,
                "host failed to start: {:?}",
                snap.last_error
            );
            std::thread::sleep(Duration::from_millis(25));
        };

        struct CountingHandler {
            frames: u32,
        }
        impl ClientHandler for CountingHandler {
            fn on_stream_config(&mut self, _cfg: &StreamConfig) -> HandlerResult {
                Ok(Flow::Continue)
            }
            fn on_codec_config(&mut self, _frame: VideoFrame) -> HandlerResult {
                Ok(Flow::Continue)
            }
            fn on_video_frame(&mut self, _frame: VideoFrame, _received_us: u64) -> HandlerResult {
                self.frames += 1;
                if self.frames >= 5 {
                    Ok(Flow::Stop)
                } else {
                    Ok(Flow::Continue)
                }
            }
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut handler = CountingHandler { frames: 0 };
        rt.block_on(async {
            let link = Link::connect_tcp(addr).await.unwrap();
            let caps = ClientCaps {
                display: DisplayInfo {
                    width_px: 640,
                    height_px: 360,
                    density_dpi: 160,
                    refresh_rates_mhz: vec![60_000],
                    current_refresh_mhz: 60_000,
                },
                decoders: vec![DecoderCaps {
                    codec: Codec::H264,
                    max_width: 1920,
                    max_height: 1080,
                    max_fps: 60,
                    hardware: false,
                    low_latency: true,
                    name: "test-h264".into(),
                }],
                max_touch_points: 0,
                stylus: false,
            };
            let handle = ClientHandle::new();
            let client_cfg = ClientConfig::new("smoke-test-client", caps);
            run_client(link, client_cfg, &handle, &mut handler)
                .await
                .unwrap();
        });
        assert!(
            handler.frames >= 5,
            "expected >= 5 frames, got {}",
            handler.frames
        );

        ctrl.stop();
        let stop_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = ctrl.snapshot();
            if !snap.running && matches!(snap.status, HostStatus::Stopped) {
                break;
            }
            assert!(Instant::now() < stop_deadline, "host did not stop cleanly");
            std::thread::sleep(Duration::from_millis(25));
        }
        ctrl.shutdown();
    }
}
