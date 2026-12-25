use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TailscaleInfo {
    pub cli_installed: bool,
    pub interface_ipv4: Option<String>,
    pub dns_name: Option<String>,
    pub tailnet: Option<String>,
}

pub fn is_tailscale_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

pub fn detect_tailscale_ipv4() -> Option<Ipv4Addr> {
    if let Some(ip) = detect_via_ifaddrs() {
        return Some(ip);
    }
    let out = Command::new("tailscale").args(["ip", "-4"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().parse::<Ipv4Addr>().ok())
        .filter(|&ip| is_tailscale_cgnat(ip))
}

fn detect_via_ifaddrs() -> Option<Ipv4Addr> {
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 {
        return None;
    }
    let mut fallback: Option<Ipv4Addr> = None;
    let mut preferred: Option<Ipv4Addr> = None;
    let mut cur = ifap;
    while !cur.is_null() {
        unsafe {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET {
                let sa = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let ip = Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
                if is_tailscale_cgnat(ip) {
                    let name = if !ifa.ifa_name.is_null() {
                        std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy()
                    } else {
                        std::borrow::Cow::Borrowed("")
                    };
                    if name.starts_with("tailscale") {
                        preferred = Some(ip);
                    } else if fallback.is_none() {
                        fallback = Some(ip);
                    }
                }
            }
            cur = ifa.ifa_next;
        }
    }
    unsafe {
        libc::freeifaddrs(ifap);
    }
    preferred.or(fallback)
}

pub fn resolve_bind_addr(configured: &str, default_port: u16) -> (String, &'static str) {
    let trimmed = configured.trim();
    if trimmed.eq_ignore_ascii_case("tailscale") || trimmed.starts_with("tailscale:") {
        let port = trimmed
            .split_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        if let Some(ip) = detect_tailscale_ipv4() {
            return (format!("{ip}:{port}"), "tailscale");
        }
        return (format!("127.0.0.1:{port}"), "loopback-fallback");
    }
    if let Ok(sock) = trimmed.parse::<std::net::SocketAddr>() {
        let kind = match sock.ip() {
            IpAddr::V4(v4) if v4.is_loopback() => "loopback",
            IpAddr::V4(v4) if is_tailscale_cgnat(v4) => "tailscale",
            IpAddr::V4(v4) if v4.is_unspecified() => "all-interfaces",
            _ => "custom",
        };
        return (trimmed.to_string(), kind);
    }
    (trimmed.to_string(), "custom")
}

pub fn inspect_tailscale() -> TailscaleInfo {
    let cli_installed = crate::env::cmd_exists("tailscale");
    let interface_ipv4 = detect_tailscale_ipv4().map(|ip| ip.to_string());
    let (dns_name, tailnet) = if cli_installed {
        read_tailscale_status_meta()
    } else {
        (None, None)
    };
    TailscaleInfo {
        cli_installed,
        interface_ipv4,
        dns_name,
        tailnet,
    }
}

fn read_tailscale_status_meta() -> (Option<String>, Option<String>) {
    let Ok(out) = Command::new("tailscale").args(["status", "--json"]).output() else {
        return (None, None);
    };
    if !out.status.success() {
        return (None, None);
    }
    let Ok(text) = String::from_utf8(out.stdout) else {
        return (None, None);
    };
    let dns = extract_json_str(&text, "\"DNSName\"");
    let net = extract_json_str(&text, "\"MagicDNSSuffix\"");
    (dns, net)
}

fn extract_json_str(text: &str, key: &str) -> Option<String> {
    let pos = text.find(key)?;
    let rest = &text[pos + key.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let after = after.strip_prefix('"')?;
    let end = after.find('"')?;
    let val = after[..end].trim_end_matches('.');
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

pub fn generate_acl_policy(port: u16) -> String {
    format!(
        r#"{{
  "tagOwners": {{
    "tag:bifrost": ["autogroup:admin"]
  }},
  "grants": [
    {{
      "src": ["tag:bifrost"],
      "dst": ["tag:bifrost"],
      "ip": ["tcp:{port}"]
    }}
  ]
}}"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_tailscale_cgnat() {
        assert!(is_tailscale_cgnat(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_cgnat(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(100, 128, 0, 1)));
    }
}
