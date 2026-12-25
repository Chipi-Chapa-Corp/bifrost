use anyhow::{Context, Result, bail};
use bifrost_core::cgroup::inspect_cgroups;
use bifrost_core::config::Config;
use bifrost_core::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn run_install(
    layer_so_override: Option<PathBuf>,
    enable_flatpak: bool,
    install_systemd: bool,
    print_dmem_dropin: bool,
) -> Result<()> {
    let so_src = locate_layer_so(layer_so_override)?;
    let ldir = env::layer_dir();
    let imp_dir = env::implicit_layer_dir();
    fs::create_dir_all(&ldir)?;
    fs::create_dir_all(&imp_dir)?;

    let so_dst = ldir.join("libVkLayer_bifrost_preempt.so");
    fs::copy(&so_src, &so_dst)
        .with_context(|| format!("copy {} -> {}", so_src.display(), so_dst.display()))?;

    let container_manifest = render_manifest("./libVkLayer_bifrost_preempt.so");
    fs::write(ldir.join("VkLayer_bifrost_preempt.json"), container_manifest)?;

    let host_manifest = render_manifest(&so_dst.display().to_string());
    fs::write(imp_dir.join("VkLayer_bifrost_preempt.json"), host_manifest)?;

    println!("Installed Vulkan layer -> {}", so_dst.display());
    println!("Installed implicit manifest -> {}", imp_dir.join("VkLayer_bifrost_preempt.json").display());

    let cfg_path = Config::default_path();
    let cfg = Config::load_or_create(&cfg_path)?;
    println!("Config ready -> {}", cfg_path.display());

    if install_systemd {
        let systemd_dir = env::home_dir().join(".config/systemd/user");
        fs::create_dir_all(&systemd_dir)?;

        let bifrostd_bin = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("bifrostd")))
            .filter(|p| p.exists())
            .unwrap_or_else(|| env::home_dir().join(".local/bin/bifrostd"));

        let service = format!(
            "[Unit]\n\
Description=Bifrost GPU preemption governor & P2P mesh daemon\n\
After=graphical-session.target\n\
\n\
[Service]\n\
ExecStart={}\n\
Restart=on-failure\n\
RestartSec=2\n\
\n\
[Install]\n\
WantedBy=default.target\n",
            bifrostd_bin.display()
        );
        fs::write(systemd_dir.join("bifrostd.service"), service)?;

        let slice = bifrost_core::config::render_guest_slice_unit(&cfg.share);
        fs::write(systemd_dir.join("bifrost.slice"), slice)?;
        let _ = fs::remove_file(systemd_dir.join("bifrost-guest.slice"));
        println!("Installed user systemd units -> {}", systemd_dir.display());
        println!("  Run: systemctl --user daemon-reload && systemctl --user enable --now bifrostd");
    }

    if enable_flatpak {
        if !env::cmd_exists("flatpak") {
            println!("Skipping Flatpak override: flatpak CLI not found");
        } else {
            let status = Command::new("flatpak")
                .args([
                    "override",
                    "--user",
                    &format!("--filesystem={}:ro", ldir.display()),
                    "--filesystem=xdg-run/bifrost/shm:ro",
                ])
                .status()
                .context("run flatpak override")?;
            if status.success() {
                println!("Applied user Flatpak read-only overrides for Bifrost layer & SHM");
            } else {
                bail!("flatpak override exited with {status}");
            }
        }
    }

    if print_dmem_dropin {
        println!("\nTo enable unprivileged AMD VRAM cgroup limits (dmem.low / dmem.max) on Fedora 45+ / Linux 6.15+:");
        println!("  sudo mkdir -p /etc/systemd/system/user@.service.d");
        println!("  sudo tee /etc/systemd/system/user@.service.d/bifrost-dmem.conf <<'EOF'");
        println!("[Service]");
        println!("Delegate=cpu cpuset io memory pids dmem");
        println!("EOF");
        println!("  sudo systemctl daemon-reload");
    }

    Ok(())
}

pub fn run_doctor() -> Result<()> {
    let host = env::detect_environment();
    let cfg = Config::load_or_create(&Config::default_path())?;
    let cg = inspect_cgroups(&cfg.cgroup.guest_slice);

    let check = |ok: bool, label: &str, detail: String| {
        let icon = if ok { "\x1b[32m✓\x1b[0m" } else { "\x1b[33m!\x1b[0m" };
        println!("  {icon} {:<24} {detail}", label);
    };

    println!("\x1b[1mbifrost doctor\x1b[0m\n");
    check(true, "OS", format!("{}{}", host.os_pretty, if host.is_atomic_fedora { " (Atomic/OSTree)" } else { "" }));
    check(true, "Kernel", host.kernel);
    check(
        host.layer_installed,
        "Vulkan layer",
        if host.layer_installed {
            host.layer_dir.display().to_string()
        } else {
            "not installed — run `bifrost install`".into()
        },
    );
    check(
        host.shm_path.exists(),
        "SHM control block",
        if host.shm_path.exists() {
            host.shm_path.display().to_string()
        } else {
            "missing — start `bifrostd`".into()
        },
    );
    check(
        host.socket_path.exists(),
        "bifrostd IPC",
        if host.socket_path.exists() {
            host.socket_path.display().to_string()
        } else {
            "not listening — start `bifrostd`".into()
        },
    );
    check(
        cg.kernel_has_dmem,
        "Kernel dmem cgroup",
        if cg.kernel_has_dmem {
            format!("enabled ({} VRAM regions)", cg.dmem_regions.len())
        } else {
            "requires Linux 6.15+ with amdgpu/xe".into()
        },
    );
    check(
        cg.user_slice_has_dmem,
        "User slice dmem",
        if cg.user_slice_has_dmem {
            "delegated".into()
        } else {
            "not delegated yet — run `bifrost install --dmem-dropin` for setup".into()
        },
    );
    check(host.has_podman || host.has_docker, "Container runtime", format!("podman={} docker={}", host.has_podman, host.has_docker));
    check(host.has_flatpak, "Flatpak", if host.has_flatpak { "available".into() } else { "not installed".into() });
    check(host.has_gamemode, "GameMode", if host.has_gamemode { "available".into() } else { "not installed (optional)".into() });
    check(host.has_tailscale, "Tailscale", if host.has_tailscale { "available".into() } else { "not installed (optional)".into() });
    Ok(())
}

fn locate_layer_so(override_path: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = override_path {
        if p.exists() {
            return Ok(p);
        }
        bail!("specified layer .so does not exist: {}", p.display());
    }
    let candidates = [
        PathBuf::from("layer/libVkLayer_bifrost_preempt.so"),
        env::layer_dir().join("libVkLayer_bifrost_preempt.so"),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("libVkLayer_bifrost_preempt.so")))
            .unwrap_or_default(),
        PathBuf::from("/usr/local/lib/bifrost/libVkLayer_bifrost_preempt.so"),
    ];
    for c in candidates {
        if c.as_os_str().is_empty() {
            continue;
        }
        if Path::new(&c).exists() {
            return Ok(c);
        }
    }
    bail!("could not locate libVkLayer_bifrost_preempt.so — build `layer/` or pass --layer-so <path>")
}

fn render_manifest(lib_path: &str) -> String {
    format!(
        r#"{{
  "file_format_version": "1.1.2",
  "layer": {{
    "name": "VK_LAYER_BIFROST_preempt",
    "type": "GLOBAL",
    "library_path": "{lib_path}",
    "api_version": "1.4.304",
    "implementation_version": "1",
    "description": "Bifrost AMD/Vulkan GPU priority and zero-deadlock preemption layer",
    "functions": {{
      "vkNegotiateLoaderLayerInterfaceVersion": "vkNegotiateLoaderLayerInterfaceVersion",
      "vkGetInstanceProcAddr": "vkGetInstanceProcAddr",
      "vkGetDeviceProcAddr": "vkGetDeviceProcAddr"
    }},
    "enable_environment": {{
      "BIFROST_PREEMPT": "1"
    }},
    "disable_environment": {{
      "BIFROST_DISABLE": "1"
    }}
  }}
}}
"#
    )
}
