use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CpuTelemetry {
    pub cores: usize,
    pub busy_pct: f32,
    pub load_1m: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryTelemetry {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuTelemetry {
    pub card: String,
    pub pci_slot: String,
    pub vendor: String,
    pub vendor_id: String,
    pub device_id: String,
    pub busy_pct: u32,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    pub is_discrete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    Owner,
    OwnerFlatpak,
    Guest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuClient {
    pub pid: i32,
    pub uid: u32,
    pub comm: String,
    pub cgroup: String,
    pub role: ClientRole,
    pub vram_bytes: u64,
    pub gfx_ns: u64,
    pub compute_ns: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CpuTimes {
    pub total: u64,
    pub idle: u64,
}

pub fn read_cpu_times() -> Option<CpuTimes> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "cpu" {
        return None;
    }
    let vals: Vec<u64> = parts.filter_map(|p| p.parse::<u64>().ok()).collect();
    if vals.len() < 4 {
        return None;
    }
    let total: u64 = vals.iter().sum();
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    Some(CpuTimes { total, idle })
}

pub fn compute_cpu_telemetry(prev: Option<CpuTimes>, curr: Option<CpuTimes>) -> CpuTelemetry {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let load_1m = fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f32>().ok())
        .unwrap_or(0.0);

    let busy_pct = match (prev, curr) {
        (Some(p), Some(c)) if c.total > p.total => {
            let dt = (c.total - p.total) as f64;
            let di = c.idle.saturating_sub(p.idle) as f64;
            (((dt - di) / dt) * 100.0).clamp(0.0, 100.0) as f32
        }
        _ => 0.0,
    };

    CpuTelemetry {
        cores,
        busy_pct,
        load_1m,
    }
}

pub fn read_memory_telemetry() -> MemoryTelemetry {
    let Ok(text) = fs::read_to_string("/proc/meminfo") else {
        return MemoryTelemetry::default();
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = parse_kb(rest);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = parse_kb(rest);
        }
    }
    let total_bytes = total_kb * 1024;
    let available_bytes = avail_kb * 1024;
    MemoryTelemetry {
        total_bytes,
        available_bytes,
        used_bytes: total_bytes.saturating_sub(available_bytes),
    }
}

fn parse_kb(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0)
}

pub fn read_gpus() -> Vec<GpuTelemetry> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut gpus = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        let vendor_id = read_trimmed(&dev.join("vendor")).unwrap_or_default();
        if vendor_id.is_empty() {
            continue;
        }
        let device_id = read_trimmed(&dev.join("device")).unwrap_or_default();
        let pci_slot = fs::read_link(&dev)
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
            .unwrap_or_else(|| name.clone());
        let busy_pct = read_trimmed(&dev.join("gpu_busy_percent"))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let vram_total_bytes = read_trimmed(&dev.join("mem_info_vram_total"))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let vram_used_bytes = read_trimmed(&dev.join("mem_info_vram_used"))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let vendor = match vendor_id.as_str() {
            "0x1002" => "AMD".into(),
            "0x10de" => "NVIDIA".into(),
            "0x8086" => "Intel".into(),
            other => other.into(),
        };
        let is_discrete = vram_total_bytes >= 2 * 1024 * 1024 * 1024;
        gpus.push(GpuTelemetry {
            card: name,
            pci_slot,
            vendor,
            vendor_id,
            device_id,
            busy_pct,
            vram_total_bytes,
            vram_used_bytes,
            is_discrete,
        });
    }
    gpus.sort_by(|a, b| b.vram_total_bytes.cmp(&a.vram_total_bytes));
    gpus
}

pub fn scan_gpu_clients(guest_slice_name: &str) -> Vec<GpuClient> {
    let Ok(proc_dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut clients = Vec::new();
    for entry in proc_dir.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<i32>() else {
            continue;
        };
        let proc_path = entry.path();
        let fdinfo_dir = proc_path.join("fdinfo");
        let Ok(fds) = fs::read_dir(&fdinfo_dir) else {
            continue;
        };

        let mut seen_clients: HashMap<String, (u64, u64, u64)> = HashMap::new();
        for fd_entry in fds.flatten() {
            let Ok(content) = fs::read_to_string(fd_entry.path()) else {
                continue;
            };
            if !content.contains("drm-driver:") {
                continue;
            }
            let mut client_id = String::new();
            let mut vram = 0u64;
            let mut gfx = 0u64;
            let mut compute = 0u64;
            for line in content.lines() {
                if let Some(v) = line.strip_prefix("drm-client-id:") {
                    client_id = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("drm-memory-vram:") {
                    vram = parse_drm_bytes(v);
                } else if let Some(v) = line.strip_prefix("drm-engine-gfx:") {
                    gfx = parse_drm_ns(v);
                } else if let Some(v) = line.strip_prefix("drm-engine-compute:") {
                    compute = parse_drm_ns(v);
                }
            }
            if client_id.is_empty() {
                continue;
            }
            seen_clients.entry(client_id).or_insert((vram, gfx, compute));
        }

        if seen_clients.is_empty() {
            continue;
        }

        let (mut total_vram, mut total_gfx, mut total_compute) = (0u64, 0u64, 0u64);
        for (v, g, c) in seen_clients.values() {
            total_vram = total_vram.saturating_add(*v);
            total_gfx = total_gfx.saturating_add(*g);
            total_compute = total_compute.saturating_add(*c);
        }

        let comm = read_trimmed(&proc_path.join("comm")).unwrap_or_default();
        let cgroup = read_trimmed(&proc_path.join("cgroup"))
            .and_then(|s| s.split("::").nth(1).map(|v| v.to_string()))
            .unwrap_or_default();
        let uid = read_uid(&proc_path.join("status")).unwrap_or(0);
        let has_preempt_env = fs::read(proc_path.join("environ"))
            .ok()
            .map(|bytes| {
                bytes
                    .split(|&b| b == 0)
                    .any(|kv| kv == b"BIFROST_PREEMPT=1")
            })
            .unwrap_or(false);

        let role = if has_preempt_env || (!guest_slice_name.is_empty() && cgroup.contains(guest_slice_name)) {
            ClientRole::Guest
        } else if cgroup.contains("flatpak") {
            ClientRole::OwnerFlatpak
        } else {
            ClientRole::Owner
        };

        clients.push(GpuClient {
            pid,
            uid,
            comm,
            cgroup,
            role,
            vram_bytes: total_vram,
            gfx_ns: total_gfx,
            compute_ns: total_compute,
        });
    }
    clients.sort_by(|a, b| b.vram_bytes.cmp(&a.vram_bytes));
    clients
}

fn read_uid(status_path: &Path) -> Option<u32> {
    let text = fs::read_to_string(status_path).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse::<u32>().ok();
        }
    }
    None
}

fn parse_drm_bytes(v: &str) -> u64 {
    let mut parts = v.split_whitespace();
    let num = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    match parts.next().unwrap_or("") {
        "KiB" => num * 1024,
        "MiB" => num * 1024 * 1024,
        "GiB" => num * 1024 * 1024 * 1024,
        _ => num,
    }
}

fn parse_drm_ns(v: &str) -> u64 {
    let mut parts = v.split_whitespace();
    let num = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    match parts.next().unwrap_or("") {
        "us" => num * 1_000,
        "ms" => num * 1_000_000,
        "s" => num * 1_000_000_000,
        _ => num,
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_drm_units() {
        assert_eq!(parse_drm_bytes("512 KiB"), 512 * 1024);
        assert_eq!(parse_drm_bytes("4096 MiB"), 4096 * 1024 * 1024);
        assert_eq!(parse_drm_ns("12345 ns"), 12345);
        assert_eq!(parse_drm_ns("50 ms"), 50_000_000);
    }
}
