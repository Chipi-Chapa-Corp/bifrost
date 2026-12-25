use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub node_name: String,
    #[serde(default = "default_listen_addr")]
    pub listen_addr: String,
    #[serde(default)]
    pub share: ShareConfig,
    #[serde(default)]
    pub governor: GovernorConfig,
    #[serde(default)]
    pub cgroup: CgroupConfig,
    #[serde(default)]
    pub peers: Vec<PeerConfig>,
    #[serde(default)]
    pub guests: Vec<GuestPolicy>,
}

fn default_listen_addr() -> String {
    "tailscale:7420".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareConfig {
    #[serde(default = "default_true")]
    pub allow_gpu: bool,
    #[serde(default)]
    pub max_cpus: Option<f32>,
    #[serde(default = "default_true")]
    pub cpu_idle: bool,
    #[serde(default = "default_cpu_weight")]
    pub cpu_weight: u32,
    #[serde(default)]
    pub max_ram_mb: Option<u64>,
    #[serde(default)]
    pub max_vram_mb: Option<u64>,
    #[serde(default)]
    pub owner_vram_reserve_mb: Option<u64>,
    #[serde(default = "default_max_disk_mb")]
    pub max_disk_mb: u64,
    #[serde(default = "default_max_concurrent_jobs")]
    pub max_concurrent_jobs: usize,
    #[serde(default = "default_true")]
    pub read_only_rootfs: bool,
}

fn default_true() -> bool {
    true
}

fn default_cpu_weight() -> u32 {
    10
}

fn default_max_disk_mb() -> u64 {
    20_480
}

fn default_max_concurrent_jobs() -> usize {
    2
}

impl Default for ShareConfig {
    fn default() -> Self {
        Self {
            allow_gpu: true,
            max_cpus: None,
            cpu_idle: true,
            cpu_weight: 10,
            max_ram_mb: None,
            max_vram_mb: None,
            owner_vram_reserve_mb: None,
            max_disk_mb: default_max_disk_mb(),
            max_concurrent_jobs: default_max_concurrent_jobs(),
            read_only_rootfs: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GovernorConfig {
    pub poll_interval_ms: u64,
    pub owner_pause_busy_pct: u32,
    pub owner_throttle_busy_pct: u32,
    pub owner_pause_vram_mb: u64,
    pub throttle_delay_us: u32,
    pub resume_cooldown_sec: u64,
    pub force_low_priority: bool,
    pub ignored_compositors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CgroupConfig {
    pub guest_slice: String,
    pub guest_cpu_weight: u32,
    pub guest_memory_max_ratio: f64,
    pub guest_vram_max_ratio: f64,
    pub owner_vram_low_ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerConfig {
    pub name: String,
    pub url: String,
    pub token: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuestPolicy {
    pub name: String,
    pub token: String,
    #[serde(default = "default_guest_image")]
    pub default_image: String,
    #[serde(default)]
    pub allowed_images: Vec<String>,
    #[serde(default)]
    pub allow_gpu: bool,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_guest_memory_mb")]
    pub memory_max_mb: u64,
    #[serde(default = "default_guest_disk_mb")]
    pub max_disk_mb: u64,
    #[serde(default = "default_guest_pids")]
    pub pids_limit: u32,
    #[serde(default = "default_true")]
    pub read_only_rootfs: bool,
}

fn default_guest_image() -> String {
    "docker.io/library/ubuntu:24.04".into()
}

fn default_guest_memory_mb() -> u64 {
    8192
}

fn default_guest_disk_mb() -> u64 {
    10_240
}

fn default_guest_pids() -> u32 {
    256
}

impl Default for GovernorConfig {
    fn default() -> Self {
        Self {
            poll_interval_ms: 500,
            owner_pause_busy_pct: 35,
            owner_throttle_busy_pct: 12,
            owner_pause_vram_mb: 768,
            throttle_delay_us: 12_000,
            resume_cooldown_sec: 8,
            force_low_priority: true,
            ignored_compositors: vec![
                "gnome-shell".into(),
                "kwin_wayland".into(),
                "Hyprland".into(),
                "sway".into(),
                "niri".into(),
                "cosmic-comp".into(),
                "Xwayland".into(),
                "xdg-desktop-por".into(),
            ],
        }
    }
}

impl Default for CgroupConfig {
    fn default() -> Self {
        Self {
            guest_slice: "bifrost.slice".into(),
            guest_cpu_weight: 10,
            guest_memory_max_ratio: 0.65,
            guest_vram_max_ratio: 0.75,
            owner_vram_low_ratio: 0.35,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let host = fs::read_to_string("/etc/hostname")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "bifrost-node".into());
        Self {
            node_name: host,
            listen_addr: default_listen_addr(),
            share: ShareConfig::default(),
            governor: GovernorConfig::default(),
            cgroup: CgroupConfig::default(),
            peers: Vec::new(),
            guests: Vec::new(),
        }
    }
}

impl GuestPolicy {
    pub fn new(
        name: String,
        default_image: String,
        allowed_images: Vec<String>,
        allow_gpu: bool,
        allow_network: bool,
        memory_max_mb: u64,
        max_disk_mb: u64,
    ) -> Self {
        let allowlist = if allowed_images.is_empty() {
            vec![default_image.clone()]
        } else {
            allowed_images
        };
        Self {
            name,
            token: format!("bfg_{}", Uuid::new_v4().simple()),
            default_image,
            allowed_images: allowlist,
            allow_gpu,
            allow_network,
            memory_max_mb,
            max_disk_mb,
            pids_limit: default_guest_pids(),
            read_only_rootfs: true,
        }
    }

    pub fn is_image_allowed(&self, image: &str) -> bool {
        if self.allowed_images.is_empty() {
            return image == self.default_image;
        }
        self.allowed_images.iter().any(|pat| {
            if pat == "*" {
                true
            } else if let Some(prefix) = pat.strip_suffix('*') {
                image.starts_with(prefix)
            } else {
                image == pat
            }
        })
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn render_guest_slice_unit(share: &ShareConfig) -> String {
    let mut unit = String::from(
        "[Unit]\n\
Description=Bifrost low-priority guest workloads slice\n\
\n\
[Slice]\n",
    );
    if share.cpu_idle {
        unit.push_str("CPUWeight=idle\n");
    } else {
        unit.push_str(&format!("CPUWeight={}\n", share.cpu_weight.clamp(1, 10000)));
    }
    unit.push_str("IOWeight=10\n");
    if let Some(cpus) = share.max_cpus
        && cpus > 0.0
    {
        let quota_pct = (cpus * 100.0).round() as u32;
        unit.push_str(&format!("CPUQuota={quota_pct}%\n"));
    }
    if let Some(ram_mb) = share.max_ram_mb
        && ram_mb > 0
    {
        let high_mb = ((ram_mb as f64) * 0.9).round() as u64;
        unit.push_str(&format!("MemoryHigh={high_mb}M\n"));
        unit.push_str(&format!("MemoryMax={ram_mb}M\n"));
    }
    unit
}

impl Config {
    pub fn default_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg).join("bifrost").join("config.toml");
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(home).join(".config").join("bifrost").join("config.toml")
    }

    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let text = fs::read_to_string(path)
                .with_context(|| format!("read config {}", path.display()))?;
            let cfg: Self = toml::from_str(&text)
                .with_context(|| format!("parse config {}", path.display()))?;
            return Ok(cfg);
        }
        let cfg = Self::default();
        cfg.save(path)?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create config dir {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("serialize config")?;
        fs::write(path, text).with_context(|| format!("write config {}", path.display()))?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_allowlist_and_ct_eq() {
        let g = GuestPolicy::new(
            "andrey".into(),
            "docker.io/library/ubuntu:24.04".into(),
            vec!["ghcr.io/ggml-org/*".into(), "docker.io/library/rust:1.85".into()],
            true,
            false,
            8192,
            10240,
        );
        assert!(g.is_image_allowed("ghcr.io/ggml-org/llama.cpp:full-vulkan"));
        assert!(g.is_image_allowed("docker.io/library/rust:1.85"));
        assert!(!g.is_image_allowed("evil.io/miner:latest"));
        assert!(constant_time_eq(b"bfg_abc", b"bfg_abc"));
        assert!(!constant_time_eq(b"bfg_abc", b"bfg_abd"));
    }
}
