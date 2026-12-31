//! Zero-dependency Tailscale IPv4 (`100.64.0.0/10`), LAN/USB IP, and mobile peer discovery.

use std::net::{Ipv4Addr, UdpSocket};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct PeerDevice {
    pub name: String,
    pub ip: Ipv4Addr,
    pub os: String,
    pub online: bool,
}

#[derive(Clone, Debug)]
pub struct TailscaleInfo {
    pub local_ip: Option<Ipv4Addr>,
    pub lan_ip: Option<Ipv4Addr>,
    pub hostname: String,
    pub peers: Vec<PeerDevice>,
}

fn find_tailscale_exe() -> &'static str {
    let default_win = r"C:\Program Files\Tailscale\tailscale.exe";
    if std::path::Path::new(default_win).exists() {
        default_win
    } else {
        "tailscale"
    }
}

fn detect_lan_ipv4(ts_ip: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.168.1.1:80").ok()?;
    if let Ok(std::net::SocketAddr::V4(addr)) = sock.local_addr() {
        let ip = *addr.ip();
        if !ip.is_loopback() && !ip.is_unspecified() && Some(ip) != ts_ip {
            return Some(ip);
        }
    }
    None
}

pub fn query_tailscale() -> TailscaleInfo {
    let exe = find_tailscale_exe();
    let mut local_ip = None;
    let mut hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| String::from("PC"));
    let mut peers = Vec::new();

    if let Ok(out) = Command::new(exe).args(["ip", "-4"]).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if let Ok(ip) = line.trim().parse::<Ipv4Addr>() {
                    local_ip = Some(ip);
                    break;
                }
            }
        }
    }

    if let Ok(out) = Command::new(exe).arg("status").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 {
                    if let Ok(ip) = cols[0].parse::<Ipv4Addr>() {
                        let name = cols[1];
                        let os = cols[3];
                        if Some(ip) == local_ip {
                            hostname = name.to_string();
                        } else {
                            let online = !line.contains("offline");
                            let is_mobile = os.eq_ignore_ascii_case("android")
                                || os.eq_ignore_ascii_case("ios");
                            if is_mobile || online {
                                peers.push(PeerDevice {
                                    name: name.to_string(),
                                    ip,
                                    os: os.to_string(),
                                    online,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Prioritize mobile devices first, then online devices
    peers.sort_by_key(|p| {
        let mobile_rank = if p.os.eq_ignore_ascii_case("android") || p.os.eq_ignore_ascii_case("ios") {
            0
        } else {
            1
        };
        let online_rank = if p.online { 0 } else { 1 };
        (mobile_rank, online_rank)
    });

    let lan_ip = detect_lan_ipv4(local_ip);

    TailscaleInfo {
        local_ip,
        lan_ip,
        hostname,
        peers,
    }
}
