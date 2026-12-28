//! Direct PC-to-PC Ethernet link setup, peer discovery, and Wake-on-LAN (Linux NetworkManager).
//!
//! Configures an Ethernet interface in NetworkManager `shared` mode (`10.42.0.1/24` + DHCP + NAT)
//! so a second PC plugged in with a single Ethernet cable automatically gets an IP address,
//! shares this PC's internet connection, streams `ezdisplay` over low-latency local TCP, and can
//! be powered on via Wake-on-LAN magic packets over that LAN cable.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

/// Default `ezd-host` TCP port.
pub const DEFAULT_PORT: u16 = 27183;

/// One-liner to enable LAN TCP, 2-frame pipelining, and 144 Hz on a Linux `ezdisplay` host.
pub const HOST_TCP_SETUP_CMD: &str = "sed -i -e 's/^listen = \"127.0.0.1:27183\"/listen = \"0.0.0.0:27183\"/' -e 's/^video_window = 1/video_window = 2/' -e 's/^max_refresh_mhz = 120000/max_refresh_mhz = 144000/' ~/.config/ezdisplay/config.toml";

/// One-liner to enable persistent Magic Packet Wake-on-LAN on a Linux host's Ethernet profile.
pub const HOST_WOL_SETUP_CMD: &str = "nmcli -t -f NAME,TYPE connection show | awk -F: '$2==\"802-3-ethernet\"{print $1}' | xargs -I{} nmcli connection modify \"{}\" 802-3-ethernet.wake-on-lan magic";

/// Observed state of a single physical Ethernet port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EthernetPort {
    pub device: String,
    pub state: String,
    pub connection: Option<String>,
    pub shared: bool,
    pub has_carrier: bool,
    pub local_ip: Option<String>,
    pub peer_ip: Option<String>,
    pub peer_mac: Option<String>,
}

impl EthernetPort {
    /// True when the Ethernet interface is connected in NetworkManager.
    pub fn is_connected(&self) -> bool {
        self.state == "connected"
    }

    /// True when a physical LAN cable link is present (including WoL standby when the peer is off).
    pub fn link_up(&self) -> bool {
        self.has_carrier || self.is_connected()
    }

    /// Best `host:port` string to use for this port's detected peer.
    pub fn peer_addr(&self) -> Option<String> {
        self.peer_ip
            .as_ref()
            .map(|ip| format!("{ip}:{DEFAULT_PORT}"))
    }
}

/// Snapshot of Ethernet interfaces and NetworkManager status.
#[derive(Debug, Clone, Default)]
pub struct EthernetSnapshot {
    pub ports: Vec<EthernetPort>,
    pub note: Option<String>,
}

/// Parses a MAC address (`AA:BB:CC:DD:EE:FF` or `AA-BB-CC-DD-EE-FF`) into 6 bytes.
pub fn parse_mac(input: &str) -> Result<[u8; 6], String> {
    let trimmed = input.trim();
    let sep = if trimmed.contains(':') {
        ':'
    } else if trimmed.contains('-') {
        '-'
    } else {
        return Err("MAC address must use ':' or '-' separators (e.g. e8:d8:d1:3d:7a:9a)".into());
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 6 {
        return Err("MAC address must have 6 hex octets (e.g. e8:d8:d1:3d:7a:9a)".into());
    }
    let mut mac = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return Err(format!("invalid MAC octet '{part}'"));
        }
        mac[i] = u8::from_str_radix(part, 16)
            .map_err(|_| format!("invalid hex in MAC octet '{part}'"))?;
    }
    Ok(mac)
}

/// Builds a standard 102-byte Wake-on-LAN Magic Packet (`6 x 0xFF` followed by `16 x MAC`).
pub fn build_wol_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0xFFu8; 102];
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&mac);
    }
    pkt
}

/// Sends a Wake-on-LAN Magic Packet strictly over `port` (requires an active LAN cable link).
pub fn send_wol(mac_str: &str, port: &EthernetPort) -> Result<String, String> {
    if !port.link_up() {
        return Err(format!(
            "No LAN cable link on {}. Connect the Ethernet cable between both machines to use Wake-on-LAN.",
            port.device
        ));
    }
    let mac = parse_mac(mac_str)?;
    let pkt = build_wol_packet(mac);

    let local_ipv4 = port
        .local_ip
        .as_deref()
        .and_then(|s| s.parse::<Ipv4Addr>().ok());
    let bind_addr = SocketAddrV4::new(local_ipv4.unwrap_or(Ipv4Addr::UNSPECIFIED), 0);
    let socket = UdpSocket::bind(bind_addr)
        .map_err(|e| format!("binding WoL socket on {bind_addr}: {e}"))?;
    socket
        .set_broadcast(true)
        .map_err(|e| format!("enabling UDP broadcast: {e}"))?;

    let mut targets = Vec::new();
    if let Some(ip) = local_ipv4 {
        let [a, b, c, _] = ip.octets();
        let subnet_bcast = Ipv4Addr::new(a, b, c, 255);
        targets.push(SocketAddrV4::new(subnet_bcast, 9));
        targets.push(SocketAddrV4::new(subnet_bcast, 7));
    }
    targets.push(SocketAddrV4::new(Ipv4Addr::BROADCAST, 9));

    let mut sent = 0usize;
    let mut last_err = None;
    for target in targets {
        match socket.send_to(&pkt, target) {
            Ok(_) => sent += 1,
            Err(e) => last_err = Some(e),
        }
    }
    if sent == 0 {
        return Err(format!(
            "failed to send Wake-on-LAN packet: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown error".into())
        ));
    }

    Ok(format!(
        "Sent Wake-on-LAN magic packet to {} over {}. Wait ~10–15 s for the host to boot, then click Connect.",
        mac_str.trim().to_ascii_lowercase(),
        port.device
    ))
}

/// Scans local Ethernet interfaces, NetworkManager `shared` mode status, and connected peers.
pub fn scan() -> EthernetSnapshot {
    #[cfg(target_os = "linux")]
    {
        scan_linux()
    }
    #[cfg(not(target_os = "linux"))]
    {
        EthernetSnapshot {
            ports: Vec::new(),
            note: Some(
                "Automatic Internet Sharing setup uses NetworkManager on Linux. On Windows, enable Internet Connection Sharing (ICS) on your Wi-Fi adapter for Ethernet, or set static IPs (10.10.0.1 / 10.10.0.2) and connect via TCP."
                    .to_string(),
            ),
        }
    }
}

/// Switches `device` (or its active NetworkManager profile) to `ipv4.method=shared` so a directly
/// connected host PC automatically receives a DHCP IP and shares this PC's internet.
pub fn enable_shared(device: &str, connection: Option<&str>) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        enable_shared_linux(device, connection)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (device, connection);
        Err("Automatic Ethernet sharing is only supported on Linux (NetworkManager).".to_string())
    }
}

/// Reverts `device`'s NetworkManager profile back to normal DHCP (`ipv4.method=auto`).
pub fn revert_dhcp(device: &str, connection: Option<&str>) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        revert_dhcp_linux(device, connection)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (device, connection);
        Err(
            "Automatic Ethernet configuration is only supported on Linux (NetworkManager)."
                .to_string(),
        )
    }
}

#[cfg(target_os = "linux")]
fn run_cmd(bin: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run {bin}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(if detail.is_empty() {
            format!("{bin} exited with {}", out.status)
        } else {
            detail
        })
    }
}

#[cfg(target_os = "linux")]
fn scan_linux() -> EthernetSnapshot {
    let raw = match run_cmd(
        "nmcli",
        &[
            "-t",
            "-f",
            "DEVICE,TYPE,STATE,CONNECTION",
            "device",
            "status",
        ],
    ) {
        Ok(out) => out,
        Err(e) => {
            return EthernetSnapshot {
                ports: Vec::new(),
                note: Some(format!("NetworkManager (nmcli) unavailable: {e}")),
            };
        }
    };

    let mut ports = Vec::new();
    for (device, state, connection) in parse_nmcli_devices(&raw) {
        let conn_name = connection.or_else(|| find_saved_connection_for_device(&device));
        let shared = conn_name.as_deref().is_some_and(|name| {
            run_cmd("nmcli", &["-g", "ipv4.method", "connection", "show", name])
                .map(|m| m.trim() == "shared")
                .unwrap_or(false)
        });
        let has_carrier = std::fs::read_to_string(format!("/sys/class/net/{device}/carrier"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        let local_ip = run_cmd("ip", &["-4", "-o", "addr", "show", "dev", &device])
            .ok()
            .and_then(|s| parse_ipv4_addr(&s));
        let (peer_ip, peer_mac) = detect_peer_info(&device, local_ip.as_deref());
        ports.push(EthernetPort {
            device,
            state,
            connection: conn_name,
            shared,
            has_carrier,
            local_ip,
            peer_ip,
            peer_mac,
        });
    }

    // Prefer ports with an active link or already-shared mode first.
    ports.sort_by_key(|p| (!p.link_up(), !p.shared, p.device.clone()));

    let note = if ports.is_empty() {
        Some("No physical Ethernet ports detected.".to_string())
    } else {
        None
    };

    EthernetSnapshot { ports, note }
}

#[cfg(target_os = "linux")]
fn find_saved_connection_for_device(device: &str) -> Option<String> {
    let out = run_cmd(
        "nmcli",
        &["-t", "-f", "NAME,TYPE,DEVICE", "connection", "show"],
    )
    .ok()?;
    let mut fallback = None;
    for line in out.lines() {
        let mut parts = line.split(':');
        let name = parts.next().unwrap_or("").trim();
        let kind = parts.next().unwrap_or("").trim();
        let dev = parts.next().unwrap_or("").trim();
        if name.is_empty() || kind != "802-3-ethernet" {
            continue;
        }
        if dev == device {
            return Some(name.to_string());
        }
        if fallback.is_none() {
            fallback = Some(name.to_string());
        }
    }
    fallback
}

#[cfg(target_os = "linux")]
fn detect_peer_info(device: &str, local_ip: Option<&str>) -> (Option<String>, Option<String>) {
    let lease_path = format!("/var/lib/NetworkManager/dnsmasq-{device}.leases");
    if let Ok(contents) = std::fs::read_to_string(&lease_path)
        && let Some((ip, mac)) = parse_dnsmasq_leases(&contents, local_ip)
    {
        return (Some(ip), mac);
    }
    if let Ok(raw) = run_cmd("ip", &["-4", "neigh", "show", "dev", device])
        && let Some((ip, mac)) = parse_ip_neigh(&raw, local_ip)
    {
        return (Some(ip), mac);
    }
    (None, None)
}

#[cfg(target_os = "linux")]
fn enable_shared_linux(device: &str, connection: Option<&str>) -> Result<String, String> {
    let conn_name = match connection.filter(|s| !s.is_empty()) {
        Some(name) => {
            run_cmd(
                "nmcli",
                &[
                    "connection",
                    "modify",
                    name,
                    "ipv4.method",
                    "shared",
                    "ipv4.addresses",
                    "",
                    "ipv4.gateway",
                    "",
                ],
            )?;
            name.to_string()
        }
        None => {
            let name = format!("ezdisplay-direct-{device}");
            let _ = run_cmd("nmcli", &["connection", "delete", &name]);
            run_cmd(
                "nmcli",
                &[
                    "connection",
                    "add",
                    "type",
                    "ethernet",
                    "ifname",
                    device,
                    "con-name",
                    &name,
                    "ipv4.method",
                    "shared",
                ],
            )?;
            name
        }
    };

    match run_cmd("nmcli", &["connection", "up", &conn_name]) {
        Ok(_) => Ok(format!(
            "Direct Ethernet sharing enabled on {device} ({conn_name}). Plug in the host PC to assign it a 10.42.0.x IP."
        )),
        Err(_) => Ok(format!(
            "Saved Direct Ethernet sharing on {device} ({conn_name}). It will activate automatically when you plug in the cable."
        )),
    }
}

#[cfg(target_os = "linux")]
fn revert_dhcp_linux(device: &str, connection: Option<&str>) -> Result<String, String> {
    let name = connection
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("No NetworkManager profile found for {device}"))?;
    run_cmd(
        "nmcli",
        &[
            "connection",
            "modify",
            name,
            "ipv4.method",
            "auto",
            "ipv4.addresses",
            "",
            "ipv4.gateway",
            "",
        ],
    )?;
    let _ = run_cmd("nmcli", &["connection", "up", name]);
    Ok(format!("Reverted {device} ({name}) to standard DHCP."))
}

/// Parses `nmcli -t -f DEVICE,TYPE,STATE,CONNECTION device status` into physical Ethernet entries.
fn parse_nmcli_devices(raw: &str) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let fields: Vec<&str> = line.splitn(4, ':').collect();
        if fields.len() < 4 {
            continue;
        }
        let device = fields[0].trim();
        let kind = fields[1].trim();
        let state = fields[2].trim();
        let conn = fields[3].trim();
        if kind != "ethernet" || device.is_empty() {
            continue;
        }
        if device.starts_with("docker")
            || device.starts_with("veth")
            || device.starts_with("virbr")
            || device.starts_with("br-")
        {
            continue;
        }
        let connection = if conn.is_empty() || conn == "--" {
            None
        } else {
            Some(conn.to_string())
        };
        out.push((device.to_string(), state.to_string(), connection));
    }
    out
}

/// Parses `ip -4 -o addr show dev <dev>` and returns the first IPv4 address (without `/prefix`).
fn parse_ipv4_addr(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let mut tokens = line.split_whitespace();
        while let Some(tok) = tokens.next() {
            if tok == "inet"
                && let Some(cidr) = tokens.next()
            {
                let ip = cidr.split('/').next().unwrap_or(cidr);
                if !ip.is_empty() {
                    return Some(ip.to_string());
                }
            }
        }
    }
    None
}

/// Parses a NetworkManager `dnsmasq-<iface>.leases` file (`<expiry> <mac> <ip> <host> <cid>`).
fn parse_dnsmasq_leases(raw: &str, local_ip: Option<&str>) -> Option<(String, Option<String>)> {
    for line in raw.lines().rev() {
        let mut parts = line.split_whitespace();
        let _expiry = parts.next();
        let mac = parts.next();
        if let Some(ip) = parts.next()
            && ip.parse::<Ipv4Addr>().is_ok()
            && Some(ip) != local_ip
        {
            let valid_mac = mac
                .filter(|m| parse_mac(m).is_ok())
                .map(|m| m.to_ascii_lowercase());
            return Some((ip.to_string(), valid_mac));
        }
    }
    None
}

/// Parses `ip -4 neigh show dev <dev>`, returning `(ip, mac)` and preferring active entries.
fn parse_ip_neigh(raw: &str, local_ip: Option<&str>) -> Option<(String, Option<String>)> {
    let mut fallback = None;
    for line in raw.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some(&ip) = tokens.first() else {
            continue;
        };
        if ip.parse::<Ipv4Addr>().is_err() || Some(ip) == local_ip {
            continue;
        }
        let mac = tokens
            .windows(2)
            .find_map(|w| (w[0] == "lladdr" && parse_mac(w[1]).is_ok()).then_some(w[1]))
            .map(|m| m.to_ascii_lowercase());
        let state = tokens.last().copied().unwrap_or("");
        if matches!(state, "REACHABLE" | "DELAY" | "PROBE") {
            return Some((ip.to_string(), mac));
        }
        if state == "STALE" && fallback.is_none() {
            fallback = Some((ip.to_string(), mac));
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::{
        build_wol_packet, parse_dnsmasq_leases, parse_ip_neigh, parse_ipv4_addr, parse_mac,
        parse_nmcli_devices,
    };

    #[test]
    fn parses_nmcli_ethernet_devices_and_filters_virtual_ones() {
        let raw = "\
wlp3s0:wifi:connected:Home Wi-Fi
eno1:ethernet:connected:Wired connection 1
enp6s0f3u1:ethernet:unavailable:--
docker0:bridge:connected:docker0
veth1234:ethernet:unmanaged:--
";
        let devs = parse_nmcli_devices(raw);
        assert_eq!(
            devs,
            vec![
                (
                    "eno1".to_string(),
                    "connected".to_string(),
                    Some("Wired connection 1".to_string())
                ),
                ("enp6s0f3u1".to_string(), "unavailable".to_string(), None),
            ]
        );
    }

    #[test]
    fn parses_ipv4_from_ip_addr() {
        let raw = "2: eno1    inet 10.42.0.1/24 brd 10.42.0.255 scope global noprefixroute eno1\\";
        assert_eq!(parse_ipv4_addr(raw).as_deref(), Some("10.42.0.1"));
    }

    #[test]
    fn parses_dnsmasq_leases_and_ip_neigh_with_mac() {
        let leases = "1766499000 e8:d8:d1:3d:7a:9a 10.42.0.44 peanut *\n";
        assert_eq!(
            parse_dnsmasq_leases(leases, Some("10.42.0.1")),
            Some((
                "10.42.0.44".to_string(),
                Some("e8:d8:d1:3d:7a:9a".to_string())
            ))
        );

        let neigh = "\
10.42.0.2 FAILED
10.42.0.44 lladdr e8:d8:d1:3d:7a:9a REACHABLE
";
        assert_eq!(
            parse_ip_neigh(neigh, Some("10.42.0.1")),
            Some((
                "10.42.0.44".to_string(),
                Some("e8:d8:d1:3d:7a:9a".to_string())
            ))
        );
    }

    #[test]
    fn parses_mac_and_builds_valid_wol_magic_packet() {
        let mac = parse_mac("E8:D8:D1:3D:7A:9A").unwrap();
        assert_eq!(mac, [0xe8, 0xd8, 0xd1, 0x3d, 0x7a, 0x9a]);
        assert_eq!(parse_mac("e8-d8-d1-3d-7a-9a").unwrap(), mac);
        assert!(parse_mac("not-a-mac").is_err());

        let pkt = build_wol_packet(mac);
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..12 + i * 6], &mac);
        }
    }
}
