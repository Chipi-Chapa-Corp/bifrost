use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub node_name: String,
    pub listen_addr: String,
    pub auth_token: String,
    #[serde(default)]
    pub governor: GovernorConfig,
    #[serde(default)]
    pub cgroup: CgroupConfig,
    #[serde(default)]
    pub peers: Vec<PeerConfig>,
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
            guest_slice: "bifrost-guest.slice".into(),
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
            listen_addr: "0.0.0.0:7420".into(),
            auth_token: format!("bf_{}", Uuid::new_v4().simple()),
            governor: GovernorConfig::default(),
            cgroup: CgroupConfig::default(),
            peers: Vec::new(),
        }
    }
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
