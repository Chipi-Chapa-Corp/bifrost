use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostEnvironment {
    pub is_atomic_fedora: bool,
    pub os_pretty: String,
    pub kernel: String,
    pub runtime_dir: PathBuf,
    pub shm_path: PathBuf,
    pub socket_path: PathBuf,
    pub layer_dir: PathBuf,
    pub implicit_layer_dir: PathBuf,
    pub has_podman: bool,
    pub has_docker: bool,
    pub has_flatpak: bool,
    pub has_gamemode: bool,
    pub has_tailscale: bool,
    pub layer_installed: bool,
}

pub fn runtime_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("bifrost");
    }
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/run/user/{uid}/bifrost"))
}

pub fn shm_dir() -> PathBuf {
    runtime_dir().join("shm")
}

pub fn shm_path() -> PathBuf {
    if let Ok(p) = std::env::var("BIFROST_SHM")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    shm_dir().join("control.shm")
}

pub fn sandboxes_dir() -> PathBuf {
    home_dir().join(".local").join("share").join("bifrost").join("sandboxes")
}

pub fn guest_sandbox_dir(guest_name: &str) -> PathBuf {
    sandboxes_dir().join(guest_name)
}

pub fn socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("BIFROST_SOCKET")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    runtime_dir().join("control.sock")
}

pub fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

pub fn layer_dir() -> PathBuf {
    home_dir().join(".local").join("share").join("bifrost").join("layer")
}

pub fn implicit_layer_dir() -> PathBuf {
    home_dir()
        .join(".local")
        .join("share")
        .join("vulkan")
        .join("implicit_layer.d")
}

pub fn is_atomic_fedora() -> bool {
    Path::new("/run/ostree-booted").exists()
}

pub fn cmd_exists(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn detect_environment() -> HostEnvironment {
    let os_pretty = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let ldir = layer_dir();
    let imp = implicit_layer_dir();
    let layer_installed =
        ldir.join("libVkLayer_bifrost_preempt.so").exists()
            && imp.join("VkLayer_bifrost_preempt.json").exists();

    HostEnvironment {
        is_atomic_fedora: is_atomic_fedora(),
        os_pretty,
        kernel,
        runtime_dir: runtime_dir(),
        shm_path: shm_path(),
        socket_path: socket_path(),
        layer_dir: ldir,
        implicit_layer_dir: imp,
        has_podman: cmd_exists("podman"),
        has_docker: cmd_exists("docker"),
        has_flatpak: cmd_exists("flatpak"),
        has_gamemode: cmd_exists("gamemoded"),
        has_tailscale: cmd_exists("tailscale"),
        layer_installed,
    }
}

pub fn container_flags(gpu: bool) -> Vec<String> {
    container_flags_with_dirs(gpu, &shm_dir(), &layer_dir())
}

pub fn container_flags_with_dirs(gpu: bool, sdir: &Path, ldir: &Path) -> Vec<String> {
    let mut flags = vec!["--cgroup-parent=bifrost.slice".into()];
    if gpu {
        flags.extend([
            "-v".into(),
            format!("{}:/run/bifrost/shm:ro,z", sdir.display()),
            "-v".into(),
            format!("{}:/run/bifrost/layer:ro,z", ldir.display()),
            "-e".into(),
            "BIFROST_PREEMPT=1".into(),
            "-e".into(),
            "BIFROST_SHM=/run/bifrost/shm/control.shm".into(),
            "-e".into(),
            "VK_ADD_IMPLICIT_LAYER_PATH=/run/bifrost/layer".into(),
            "--device".into(),
            "/dev/dri".into(),
        ]);
        if Path::new("/dev/kfd").exists() {
            flags.push("--device".into());
            flags.push("/dev/kfd".into());
        }
    }
    flags
}

pub fn flatpak_flags() -> Vec<String> {
    let sdir = shm_dir();
    let ldir = layer_dir();
    vec![
        format!("--filesystem={}:ro", ldir.display()),
        format!("--filesystem={}:ro", sdir.display()),
        "--env=BIFROST_PREEMPT=1".into(),
        format!("--env=BIFROST_SHM={}", shm_path().display()),
        format!("--env=VK_ADD_IMPLICIT_LAYER_PATH={}", ldir.display()),
    ]
}

pub fn shell_exports() -> Vec<(String, String)> {
    vec![
        ("BIFROST_PREEMPT".into(), "1".into()),
        ("BIFROST_SHM".into(), shm_path().display().to_string()),
        (
            "VK_ADD_IMPLICIT_LAYER_PATH".into(),
            layer_dir().display().to_string(),
        ),
    ]
}
