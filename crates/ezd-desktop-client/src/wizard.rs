//! Zero-flag interactive terminal wizard (`ezdisplay-cli`) for setting up and pairing
//! Host and Client machines over Direct LAN Cable (Ethernet), Wi-Fi/LAN (encrypted QUIC + PIN),
//! or USB (ADB).

use crate::config::{AppTab, CodecChoice, Config, Mode, Quality};
use crate::ethernet;
use crate::host::{self, build_service_config};
use anyhow::{Context, Result};
use ezd_fake_client::wifi::{WifiOptions, connect_wifi};
use ezd_host_service::{HostEvent, HostService};
use std::io::{self, BufRead, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Duration;

/// Normalizes a user-entered host string so bare IPs get `:27183` appended automatically.
pub fn normalize_host_addr(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('[') {
        if trimmed.contains("]:") {
            return trimmed.to_string();
        }
        return format!("{trimmed}:{}", ezd_proto::DEFAULT_PORT);
    }
    if let Some((_, port)) = trimmed.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return trimmed.to_string();
    }
    format!("{trimmed}:{}", ezd_proto::DEFAULT_PORT)
}

fn use_color() -> bool {
    std::env::var_os("NO_COLOR").is_none()
}

fn c_title(s: &str) -> String {
    if use_color() {
        format!("\x1b[1;36m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn c_ok(s: &str) -> String {
    if use_color() {
        format!("\x1b[1;32m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn c_warn(s: &str) -> String {
    if use_color() {
        format!("\x1b[1;33m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn c_err(s: &str) -> String {
    if use_color() {
        format!("\x1b[1;31m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn read_line_trimmed(prompt: &str) -> Result<Option<String>> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    let n = io::stdin().lock().read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_string()))
}

fn prompt_choice(heading: &str, options: &[&str], default_idx: usize) -> Result<Option<usize>> {
    println!("\n{}", c_title(heading));
    for (i, opt) in options.iter().enumerate() {
        println!("  {}) {opt}", i + 1);
    }
    loop {
        let prompt = format!(
            "Choose [1-{}] (default {}): ",
            options.len(),
            default_idx + 1
        );
        let Some(input) = read_line_trimmed(&prompt)? else {
            return Ok(None);
        };
        if input.is_empty() {
            return Ok(Some(default_idx));
        }
        if let Ok(n) = input.parse::<usize>()
            && (1..=options.len()).contains(&n)
        {
            return Ok(Some(n - 1));
        }
        println!("{}", c_warn("Please enter a valid number from the list."));
    }
}

fn prompt_line(label: &str, default: &str) -> Result<Option<String>> {
    let prompt = if default.is_empty() {
        format!("{label}: ")
    } else {
        format!("{label} [{default}]: ")
    };
    let Some(input) = read_line_trimmed(&prompt)? else {
        return Ok(None);
    };
    if input.is_empty() {
        Ok(Some(default.to_string()))
    } else {
        Ok(Some(input))
    }
}

fn prompt_yes_no(question: &str, default_yes: bool) -> Result<bool> {
    let hint = if default_yes { "Y/n" } else { "y/N" };
    loop {
        let Some(input) = read_line_trimmed(&format!("{question} [{hint}]: "))? else {
            return Ok(false);
        };
        if input.is_empty() {
            return Ok(default_yes);
        }
        match input.to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("{}", c_warn("Please enter y or n.")),
        }
    }
}

fn default_wifi_state_dir() -> Result<PathBuf> {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .map(|d| d.join("ezdisplay-desktop-client"))
        .context("could not determine local state directory")
}

/// Runs the zero-flag interactive terminal setup and pairing wizard.
pub fn run() -> Result<()> {
    println!(
        "{}",
        c_title("==============================================")
    );
    println!(
        "{}",
        c_title("  ezdisplay — Interactive Setup & Pairing CLI ")
    );
    println!(
        "{}",
        c_title("==============================================")
    );
    println!("No flags needed. Press Enter to accept defaults, or Ctrl+C to quit.");

    let mut config = Config::load();

    let Some(role) = prompt_choice(
        "Step 1: What role is THIS machine?",
        &[
            "Host   — share this PC's virtual display to another PC or tablet",
            "Client — view & control another PC's virtual display",
        ],
        if config.active_tab == AppTab::Host {
            0
        } else {
            1
        },
    )?
    else {
        return Ok(());
    };

    let Some(method) = prompt_choice(
        "Step 2: How are the two machines connected?",
        &[
            "Direct LAN Cable (Ethernet) — fastest, 0.2 ms, no PIN needed",
            "Wi-Fi / LAN (Encrypted QUIC) — 6-digit PIN pairing",
            "USB (Android tablet via ADB)",
        ],
        0,
    )?
    else {
        return Ok(());
    };

    match (role, method) {
        (0, 0) => host_direct_lan(&mut config),
        (0, 1) => host_wifi_pair(&mut config),
        (0, 2) => host_usb_adb(&mut config),
        (1, 0) => client_direct_lan(&mut config),
        (1, 1) => client_wifi_pair(&mut config),
        (1, 2) => client_usb_info(&mut config),
        _ => Ok(()),
    }
}

// ----------------------------------------------------------------------------- Host flows

fn host_direct_lan(config: &mut Config) -> Result<()> {
    config.active_tab = AppTab::Host;
    config.host_cfg.listen = format!("0.0.0.0:{}", ezd_proto::DEFAULT_PORT);
    config.host_cfg.max_refresh_hz = 144;
    config.host_cfg.video_window = 2;
    config.host_cfg.input = true;
    config.save().context("saving config.toml")?;

    let ips = host::detect_local_ipv4s();
    println!(
        "\n{}",
        c_ok("✓ Saved Host configuration for Direct LAN / TCP.")
    );
    if ips.is_empty() {
        println!(
            "{}",
            c_warn("No LAN IPv4 detected yet. Plug in the Ethernet cable between both PCs.")
        );
    } else {
        println!("On your Client PC, connect to:");
        for ip in &ips {
            let tag = if ip.starts_with("10.42.") {
                "Direct Ethernet"
            } else {
                "LAN / Wi-Fi"
            };
            println!(
                "  • {} ({tag})",
                c_ok(&format!("{ip}:{}", ezd_proto::DEFAULT_PORT))
            );
        }
    }

    if prompt_yes_no("\nStart hosting right now in this terminal?", true)? {
        run_host_foreground(config, false)?;
    }
    Ok(())
}

fn host_wifi_pair(config: &mut Config) -> Result<()> {
    config.active_tab = AppTab::Host;
    config.host_cfg.listen = format!("0.0.0.0:{}", ezd_proto::DEFAULT_PORT);
    config.host_cfg.wifi_enabled = true;
    config.host_cfg.input = true;
    config.save().context("saving config.toml")?;

    println!(
        "\n{}",
        c_ok("✓ Starting encrypted Wi-Fi (QUIC) host and opening pairing window...")
    );
    run_host_foreground(config, true)
}

fn host_usb_adb(config: &mut Config) -> Result<()> {
    config.active_tab = AppTab::Host;
    config.host_cfg.usb_adb = true;
    config.host_cfg.input = true;
    config.save().context("saving config.toml")?;

    println!("\nChecking for attached USB / ADB devices...");
    match std::process::Command::new("adb").arg("devices").output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            println!("{text}");
        }
        _ => {
            println!(
                "{}",
                c_warn(
                    "`adb` was not found in PATH. Install Android platform-tools (`adb`) to connect over USB."
                )
            );
        }
    }

    println!(
        "{}",
        c_ok(
            "✓ USB (ADB) hosting enabled in config.toml. Plug in your tablet with USB debugging on."
        )
    );
    if prompt_yes_no("Start USB host right now in this terminal?", true)? {
        run_host_foreground(config, false)?;
    }
    Ok(())
}

fn run_host_foreground(config: &Config, open_pairing: bool) -> Result<()> {
    let svc_cfg = build_service_config(&config.host_cfg).map_err(|e| anyhow::anyhow!(e))?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building Tokio runtime")?;

    rt.block_on(async {
        let svc = HostService::start(rt.handle(), svc_cfg)
            .map_err(|e| anyhow::anyhow!("starting host service: {e}"))?;
        let mut events = svc.events();

        let ips = host::detect_local_ipv4s();
        let port = svc
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(ezd_proto::DEFAULT_PORT);
        println!("\n{}", c_ok(&format!("Host listening on port {port}.")));
        for ip in &ips {
            println!("  Address: {ip}:{port}");
        }

        if open_pairing {
            if let Some(pin) = svc.open_pairing() {
                println!("\n{}", c_warn("┌──────────────────────────────────────────┐"));
                println!(
                    "{}",
                    c_warn(&format!("│  PAIRING PIN:  {pin}                    │"))
                );
                println!("{}", c_warn("└──────────────────────────────────────────┘"));
                println!("Run `ezdisplay-cli` on the Client PC, pick Client -> Wi-Fi, and enter this PIN.");
                println!("Waiting for the Client PC to pair... (Press Ctrl+C to stop)\n");
            } else {
                println!("{}", c_err("Wi-Fi listener is not active; cannot open pairing."));
            }
        } else {
            println!("Waiting for a client to connect... (Press Ctrl+C to stop)\n");
        }

        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);
        loop {
            tokio::select! {
                _ = &mut ctrl_c => {
                    println!("\nStopping host cleanly...");
                    break;
                }
                ev = events.recv() => {
                    match ev {
                        Ok(HostEvent::PairingOpen { pin, uri, fingerprint, .. }) => {
                            println!("  [pair] PIN: {pin}  |  Fingerprint: {fingerprint}");
                            println!("  [pair] URI: {uri}");
                        }
                        Ok(HostEvent::Paired { device }) => {
                            println!("\n{}", c_ok(&format!("✓ Paired successfully with '{device}'!")));
                            println!("  The client is now trusted and can reconnect anytime without a PIN.");
                            println!("  Host is staying online so the client can stream immediately (Ctrl+C to stop).\n");
                        }
                        Ok(HostEvent::ClientConnected(peer)) => {
                            println!("  [host] Client connected from {peer}");
                        }
                        Ok(HostEvent::SessionEnded(Ok(summary))) => {
                            println!("  [host] Session ended ({} frames sent, {:?})", summary.frames_sent, summary.end);
                        }
                        Ok(HostEvent::SessionEnded(Err(e))) => {
                            println!("  {}", c_err(&format!("[host] Session error: {e}")));
                        }
                        Ok(HostEvent::PairingFailed { peer, reason }) => {
                            println!("  {}", c_err(&format!("[pair] Pairing failed from {peer}: {reason}")));
                        }
                        Ok(HostEvent::SourceFailed(e)) => {
                            println!("  {}", c_err(&format!("[host] Virtual display source failed: {e}")));
                        }
                        Ok(HostEvent::PairingClosed { reason }) => {
                            println!("  [pair] Pairing window closed ({reason:?})");
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
        svc.stop().await;
        println!("{}", c_ok("✓ Host stopped cleanly."));
        Ok(())
    })
}

// ----------------------------------------------------------------------------- Client flows

fn client_direct_lan(config: &mut Config) -> Result<()> {
    println!("\nScanning Ethernet ports...");
    let mut snap = ethernet::scan();
    if let Some(note) = &snap.note {
        println!("{}", c_warn(note));
    }

    if let Some(port) = snap.ports.first().cloned() {
        println!(
            "Detected port: {} (state: {}, shared: {})",
            c_ok(&port.device),
            port.state,
            if port.shared { "yes" } else { "no" }
        );
        if !port.shared
            && prompt_yes_no(
                &format!(
                    "Enable Direct Ethernet Internet Sharing on {} (gives host 10.42.0.x + internet)?",
                    port.device
                ),
                true,
            )?
        {
            match ethernet::enable_shared(&port.device, port.connection.as_deref()) {
                Ok(msg) => println!("{}", c_ok(&format!("✓ {msg}"))),
                Err(e) => println!("{}", c_err(&format!("Failed to enable sharing: {e}"))),
            }
            println!("Waiting 2 seconds for the Ethernet link / peer IP...");
            std::thread::sleep(Duration::from_secs(2));
            snap = ethernet::scan();
        }
    }

    let detected_port = snap.ports.first();
    let detected_addr = detected_port.and_then(|p| p.peer_addr());
    let detected_mac = detected_port.and_then(|p| p.peer_mac.clone());

    if let Some(addr) = &detected_addr {
        println!(
            "{}",
            c_ok(&format!("✓ Detected host PC on Ethernet: {addr}"))
        );
    }
    if let Some(mac) = &detected_mac {
        println!("  Saved Wake-on-LAN MAC: {mac}");
        config.wol_mac = mac.clone();
    }

    let default_host = detected_addr.unwrap_or_else(|| config.host.clone());
    let Some(raw_host) = prompt_line("Host IP or IP:port", &default_host)? else {
        return Ok(());
    };
    let host_addr = normalize_host_addr(&raw_host);

    config.active_tab = AppTab::Client;
    config.mode = Mode::Tcp;
    config.host = host_addr.clone();
    config.quality = Quality::High;
    config.codec = CodecChoice::Hevc;
    config.save().context("saving config.toml")?;

    println!(
        "\n{}",
        c_ok(&format!(
            "✓ Saved Client settings: {host_addr} (TCP, High quality, HEVC)."
        ))
    );

    if test_tcp_reachable(&host_addr) {
        println!("{}", c_ok(&format!("✓ Verified {host_addr} is reachable!")));
        if prompt_yes_no("Launch the virtual display now?", true)? {
            launch_client_gui(config)?;
        }
    } else {
        println!(
            "{}",
            c_warn(&format!(
                "Port {host_addr} did not answer yet — make sure Host mode is started on the other PC, then run `ezdisplay-client`."
            ))
        );
    }
    Ok(())
}

fn client_wifi_pair(config: &mut Config) -> Result<()> {
    let snap = ethernet::scan();
    let detected = snap.ports.first().and_then(|p| p.peer_addr());
    let default_host = detected.unwrap_or_else(|| {
        if config.host == "127.0.0.1:27183" {
            String::new()
        } else {
            config.host.clone()
        }
    });

    let Some(raw_host) = prompt_line("Host IP (e.g. 192.168.100.154)", &default_host)? else {
        return Ok(());
    };
    let host_addr = normalize_host_addr(&raw_host);
    let parsed_addr: SocketAddr = host_addr
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .with_context(|| format!("invalid host address '{host_addr}'"))?;

    let Some(pin_raw) = prompt_line("6-digit PIN from Host (leave blank if already paired)", "")?
    else {
        return Ok(());
    };
    let pin = (!pin_raw.trim().is_empty()).then(|| pin_raw.trim().to_string());

    let Some(uri_raw) = prompt_line("Pairing URI (optional, press Enter to skip)", "")? else {
        return Ok(());
    };
    let uri = if uri_raw.trim().is_empty() {
        None
    } else {
        Some(ezd_link::pair::PairUri::parse(uri_raw.trim()).context("invalid pairing URI")?)
    };

    let state_dir = default_wifi_state_dir()?;
    println!("\nConnecting & pairing with {parsed_addr}...");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building Tokio runtime")?;
    let opts = WifiOptions {
        addr: Some(parsed_addr),
        pin,
        uri,
        state_dir,
        device_name: config.name.clone(),
        connect_timeout: Duration::from_secs(10),
    };

    match rt.block_on(connect_wifi(&opts)) {
        Ok((_link, outcome)) => {
            if let Some(host) = outcome.paired_with {
                println!(
                    "\n{}",
                    c_ok(&format!("✓ Paired successfully with host '{}'!", host.name))
                );
            } else {
                println!(
                    "\n{}",
                    c_ok("✓ Connected! This host is already paired and trusted.")
                );
            }
            config.active_tab = AppTab::Client;
            config.mode = Mode::Wifi;
            config.host = host_addr;
            config.pin.clear();
            config.uri.clear();
            config.save().context("saving config.toml")?;
            println!("Saved to config.toml — future connections need no PIN.");

            if prompt_yes_no("\nLaunch the virtual display now?", true)? {
                launch_client_gui(config)?;
            }
        }
        Err(e) => {
            println!("\n{}", c_err(&format!("Pairing / connection failed: {e}")));
            println!(
                "Check that the Host PC has Wi-Fi enabled, UDP port 27183 open, and a live pairing PIN."
            );
        }
    }
    Ok(())
}

fn client_usb_info(config: &mut Config) -> Result<()> {
    println!(
        "\n{}",
        c_warn("USB (ADB) is used between a PC Host and an Android tablet.")
    );
    println!("For two PCs over a cable, use option 1 (Direct LAN Cable / Ethernet).");
    if prompt_yes_no(
        "Did you want to set up THIS PC as a USB Host for an Android tablet?",
        true,
    )? {
        return host_usb_adb(config);
    }
    Ok(())
}

fn test_tcp_reachable(addr: &str) -> bool {
    addr.to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .is_some_and(|sock| TcpStream::connect_timeout(&sock, Duration::from_secs(2)).is_ok())
}

fn launch_client_gui(config: &Config) -> Result<()> {
    let exe = std::env::current_exe().context("locating ezdisplay-client binary")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(config.cli_args());
    cmd.status().context("running ezdisplay-client")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::normalize_host_addr;

    #[test]
    fn normalizes_bare_ips_and_preserves_explicit_ports() {
        assert_eq!(normalize_host_addr("10.42.0.44"), "10.42.0.44:27183");
        assert_eq!(normalize_host_addr("10.42.0.44:27183"), "10.42.0.44:27183");
        assert_eq!(normalize_host_addr("192.168.1.5:9000"), "192.168.1.5:9000");
        assert_eq!(normalize_host_addr("[::1]"), "[::1]:27183");
        assert_eq!(normalize_host_addr("[::1]:27183"), "[::1]:27183");
    }
}
