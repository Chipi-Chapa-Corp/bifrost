mod client;
mod install;
mod mcp;
mod ui;

use anyhow::{Result, bail};
use bifrost_core::config::{Config, GuestPolicy, PeerConfig, render_guest_slice_unit};
use bifrost_core::env;
use bifrost_core::protocol::{IpcRequest, IpcResponse, RunJobRequest};
use bifrost_core::shm::GpuMode;
use bifrost_core::tailscale::{
    detect_tailscale_ipv4, generate_acl_policy, inspect_tailscale, resolve_bind_addr,
};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "bifrost",
    version,
    about = "Zero-VPS home compute & AMD/Vulkan GPU preemption mesh for Linux, Atomic Fedora, Flatpaks & containers"
)]
struct Cli {
    #[arg(long, global = true, env = "BIFROST_SOCKET")]
    socket: Option<PathBuf>,

    #[arg(long, global = true, help = "Output machine-readable JSON")]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Live local status, GPU clients, dmem & headroom
    Status {
        #[arg(short, long, help = "Continuously refresh every second")]
        watch: bool,
    },
    /// Immediately pause all guest GPU jobs (clean Vulkan drain + futex sleep)
    Pause {
        #[arg(short, long)]
        reason: Option<String>,
        #[arg(long, help = "Auto-return to auto governor after duration (e.g. 30m, 2h, 90s)")]
        r#for: Option<String>,
    },
    /// Soft duty-cycle throttle so desktop stays smooth while guests keep running
    Throttle {
        #[arg(long, default_value_t = 12, help = "Inter-submit delay in milliseconds")]
        delay_ms: u32,
        #[arg(short, long)]
        reason: Option<String>,
        #[arg(long)]
        r#for: Option<String>,
    },
    /// Force full-speed RUN mode and wake all paused GPU workloads immediately
    Resume {
        #[arg(short, long)]
        reason: Option<String>,
        #[arg(long)]
        r#for: Option<String>,
    },
    /// Return control to the automatic owner-activity governor
    Auto,
    /// Run any local binary, Flatpak, or container command under Bifrost preemption
    Wrap {
        #[arg(long, default_value_t = 10)]
        cpu_weight: u32,
        #[arg(long)]
        memory_max_mb: Option<u64>,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Route and run a job on the best idle peer ('auto'), 'local', or a named peer
    Run {
        #[arg(long, default_value = "auto")]
        node: String,
        #[arg(long)]
        gpu: bool,
        #[arg(long)]
        image: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        cpu_weight: Option<u32>,
        #[arg(long)]
        memory_max_mb: Option<u64>,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Manage and probe remote mesh peers you send jobs to
    Peers {
        #[command(subcommand)]
        action: Option<PeersCmd>,
    },
    /// Manage per-teammate isolated sandboxes & tokens allowed on THIS host
    Guests {
        #[command(subcommand)]
        action: Option<GuestsCmd>,
    },
    /// Configure how much CPU, RAM, VRAM, disk, and jobs THIS host shares with guests
    Share {
        #[command(subcommand)]
        action: Option<ShareCmd>,
    },
    /// Inspect, configure, and generate least-privilege Tailscale ACLs for safe P2P mesh
    Tailscale {
        #[command(subcommand)]
        action: Option<TailscaleCmd>,
    },
    /// List or stop running jobs
    Jobs {
        #[command(subcommand)]
        action: Option<JobsCmd>,
    },
    /// Print ready-to-use environment variables or container/Flatpak flags
    Env {
        #[arg(value_enum, default_value_t = EnvFormat::Shell)]
        format: EnvFormat,
        #[arg(long, default_value_t = true)]
        gpu: bool,
    },
    /// Install Vulkan layer, systemd units, and optional Flatpak/dmem integration (Atomic Fedora safe)
    Install {
        #[arg(long)]
        layer_so: Option<PathBuf>,
        #[arg(long)]
        flatpak: bool,
        #[arg(long)]
        systemd: bool,
        #[arg(long)]
        dmem_dropin: bool,
    },
    /// Verify kernel dmem, Vulkan layer, daemon, Podman, Flatpak & peer readiness
    Doctor,
    /// Start the Model Context Protocol (MCP) stdio server for T3 Code / AI agents
    Mcp,
}

#[derive(Subcommand, Debug)]
enum PeersCmd {
    Probe,
    Add {
        name: String,
        url: String,
        token: String,
        #[arg(long)]
        tag: Vec<String>,
    },
    Remove {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
enum GuestsCmd {
    List,
    Add {
        name: String,
        #[arg(long, default_value = "docker.io/library/ubuntu:24.04")]
        image: String,
        #[arg(long, help = "Allowed image pattern (repeatable, supports trailing *; defaults to --image)")]
        allow_image: Vec<String>,
        #[arg(long, help = "Allow this guest container to use host AMD/Vulkan GPU")]
        gpu: bool,
        #[arg(long, help = "Allow outbound network inside guest container (default: --network=none)")]
        network: bool,
        #[arg(long, default_value_t = 8192)]
        memory_max_mb: u64,
        #[arg(long, default_value_t = 10240)]
        max_disk_mb: u64,
        #[arg(long, help = "Allow writing outside /workspace and /tmp (default: read-only rootfs)")]
        writable_rootfs: bool,
    },
    Rotate {
        name: String,
    },
    Remove {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
enum ShareCmd {
    Show,
    Set {
        #[arg(long, help = "Allow sharing GPU with guests (true/false)")]
        gpu: Option<bool>,
        #[arg(long, help = "systemd CPUWeight for bifrost.slice (1..10000; 10 = ~9% under contention)")]
        cpu_weight: Option<u32>,
        #[arg(long, help = "Max CPU cores for all guests combined (e.g. 8, 6.5, or 'unlimited')")]
        max_cpus: Option<String>,
        #[arg(long, help = "Max RAM for all guests combined (e.g. 16G, 8192M, or 'unlimited')")]
        max_ram: Option<String>,
        #[arg(long, help = "Max VRAM for guests via amdgpu dmem.max (e.g. 10G or 'unlimited')")]
        max_vram: Option<String>,
        #[arg(long, help = "Protected owner VRAM via amdgpu dmem.low (e.g. 6G or 'unlimited')")]
        owner_vram_reserve: Option<String>,
        #[arg(long, help = "Max sandbox disk quota per guest (e.g. 20G, 10240M)")]
        max_disk: Option<String>,
        #[arg(long, help = "Max concurrent remote guest jobs")]
        max_jobs: Option<usize>,
        #[arg(long, help = "Enforce --read-only container rootfs for guests (true/false)")]
        read_only_rootfs: Option<bool>,
    },
}

#[derive(Subcommand, Debug)]
enum TailscaleCmd {
    Status,
    Setup {
        #[arg(long, default_value_t = 7420)]
        port: u16,
    },
    Acl {
        #[arg(long, default_value_t = 7420)]
        port: u16,
    },
}

#[derive(Subcommand, Debug)]
enum JobsCmd {
    List,
    Stop { job_id: String },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum EnvFormat {
    Shell,
    Podman,
    Docker,
    Flatpak,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("\x1b[31merror:\x1b[0m {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let sock = cli.socket.as_deref();

    match cli.cmd {
        Cmd::Status { watch } => loop {
            let resp = client::send_ipc(sock, &IpcRequest::Status)?;
            match resp {
                IpcResponse::Status(st) => {
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&st)?);
                    } else {
                        if watch {
                            print!("\x1b[2J\x1b[H");
                        }
                        ui::print_status(&st);
                    }
                }
                IpcResponse::Error { error } => bail!(error),
                other => bail!("unexpected response: {other:?}"),
            }
            if !watch {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        },
        Cmd::Pause { reason, r#for } => {
            let ttl_sec = r#for.as_deref().map(parse_duration_sec).transpose()?;
            let resp = client::send_ipc(
                sock,
                &IpcRequest::SetMode {
                    mode: GpuMode::Pause,
                    throttle_delay_us: None,
                    reason,
                    ttl_sec,
                },
            )?;
            render_status_resp(resp, cli.json)?;
        }
        Cmd::Throttle {
            delay_ms,
            reason,
            r#for,
        } => {
            let ttl_sec = r#for.as_deref().map(parse_duration_sec).transpose()?;
            let resp = client::send_ipc(
                sock,
                &IpcRequest::SetMode {
                    mode: GpuMode::Throttle,
                    throttle_delay_us: Some(delay_ms.saturating_mul(1000)),
                    reason,
                    ttl_sec,
                },
            )?;
            render_status_resp(resp, cli.json)?;
        }
        Cmd::Resume { reason, r#for } => {
            let ttl_sec = r#for.as_deref().map(parse_duration_sec).transpose()?;
            let resp = client::send_ipc(
                sock,
                &IpcRequest::SetMode {
                    mode: GpuMode::Run,
                    throttle_delay_us: None,
                    reason,
                    ttl_sec,
                },
            )?;
            render_status_resp(resp, cli.json)?;
        }
        Cmd::Auto => {
            let resp = client::send_ipc(sock, &IpcRequest::SetAuto)?;
            render_status_resp(resp, cli.json)?;
        }
        Cmd::Wrap {
            cpu_weight,
            memory_max_mb,
            command,
        } => {
            let code = exec_wrap(cpu_weight, memory_max_mb, &command)?;
            return Ok(ExitCode::from(code));
        }
        Cmd::Run {
            node,
            gpu,
            image,
            cwd,
            cpu_weight,
            memory_max_mb,
            command,
        } => {
            let req = RunJobRequest {
                command,
                image,
                cwd,
                gpu,
                cpu_weight,
                memory_max_mb,
                env: Vec::new(),
            };
            let resp = client::send_ipc(
                sock,
                &IpcRequest::RunJob {
                    target_node: Some(node),
                    request: req,
                },
            )?;
            match resp {
                IpcResponse::Job(job) => {
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&job)?);
                    } else {
                        println!(
                            "Started {} on {} ({})",
                            job.id,
                            job.node,
                            job.command.join(" ")
                        );
                    }
                }
                IpcResponse::Error { error } => bail!(error),
                other => bail!("unexpected response: {other:?}"),
            }
        }
        Cmd::Peers { action } => match action.unwrap_or(PeersCmd::Probe) {
            PeersCmd::Probe => {
                let resp = client::send_ipc(sock, &IpcRequest::ProbePeers)?;
                match resp {
                    IpcResponse::Peers(peers) => {
                        if cli.json {
                            println!("{}", serde_json::to_string_pretty(&peers)?);
                        } else {
                            ui::print_peers(&peers);
                        }
                    }
                    IpcResponse::Error { error } => bail!(error),
                    other => bail!("unexpected response: {other:?}"),
                }
            }
            PeersCmd::Add {
                name,
                url,
                token,
                tag,
            } => {
                let path = Config::default_path();
                let mut cfg = Config::load_or_create(&path)?;
                cfg.peers.retain(|p| p.name != name);
                cfg.peers.push(PeerConfig {
                    name: name.clone(),
                    url: url.clone(),
                    token,
                    tags: tag,
                });
                cfg.save(&path)?;
                println!("Added peer {name} ({url}) to {}", path.display());
            }
            PeersCmd::Remove { name } => {
                let path = Config::default_path();
                let mut cfg = Config::load_or_create(&path)?;
                let before = cfg.peers.len();
                cfg.peers.retain(|p| p.name != name);
                cfg.save(&path)?;
                if cfg.peers.len() == before {
                    bail!("peer not found: {name}");
                }
                println!("Removed peer {name}");
            }
        },
        Cmd::Guests { action } => match action.unwrap_or(GuestsCmd::List) {
            GuestsCmd::List => {
                let cfg = Config::load_or_create(&Config::default_path())?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&cfg.guests)?);
                } else if cfg.guests.is_empty() {
                    println!("No guests allowed yet. Add a teammate with `bifrost guests add <name> [--gpu] [--network]`.");
                } else {
                    for g in &cfg.guests {
                        println!(
                            "{:<14} gpu={:<5} net={:<5} ram={}MiB  image={}  sandbox={}",
                            g.name,
                            g.allow_gpu,
                            g.allow_network,
                            g.memory_max_mb,
                            g.default_image,
                            env::guest_sandbox_dir(&g.name).display()
                        );
                    }
                }
            }
            GuestsCmd::Add {
                name,
                image,
                allow_image,
                gpu,
                network,
                memory_max_mb,
                max_disk_mb,
                writable_rootfs,
            } => {
                let path = Config::default_path();
                let mut cfg = Config::load_or_create(&path)?;
                cfg.guests.retain(|g| g.name != name);
                let mut policy = GuestPolicy::new(
                    name.clone(),
                    image,
                    allow_image,
                    gpu,
                    network,
                    memory_max_mb,
                    max_disk_mb,
                );
                policy.read_only_rootfs = !writable_rootfs;
                let token = policy.token.clone();
                let node = cfg.node_name.clone();
                let port = cfg.listen_addr.rsplit(':').next().unwrap_or("7420").to_string();
                let host_ip = detect_tailscale_ipv4()
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| "<your-tailscale-ip>".into());
                cfg.guests.push(policy);
                cfg.save(&path)?;
                std::fs::create_dir_all(env::guest_sandbox_dir(&name))?;
                println!("Added isolated guest '{name}' (restart bifrostd to reload)");
                println!("  token:   {token}");
                println!("  sandbox: {}", env::guest_sandbox_dir(&name).display());
                println!("  teammate command:");
                println!("    bifrost peers add {node} http://{host_ip}:{port} {token}");
            }
            GuestsCmd::Rotate { name } => {
                let path = Config::default_path();
                let mut cfg = Config::load_or_create(&path)?;
                let Some(g) = cfg.guests.iter_mut().find(|g| g.name == name) else {
                    bail!("guest not found: {name}");
                };
                g.token = format!("bfg_{}", uuid::Uuid::new_v4().simple());
                let new_tok = g.token.clone();
                cfg.save(&path)?;
                println!("Rotated token for '{name}' (restart bifrostd to reload):");
                println!("  {new_tok}");
            }
            GuestsCmd::Remove { name } => {
                let path = Config::default_path();
                let mut cfg = Config::load_or_create(&path)?;
                let before = cfg.guests.len();
                cfg.guests.retain(|g| g.name != name);
                cfg.save(&path)?;
                if cfg.guests.len() == before {
                    bail!("guest not found: {name}");
                }
                println!("Removed guest '{name}' (restart bifrostd to reload)");
            }
        },
        Cmd::Share { action } => match action.unwrap_or(ShareCmd::Show) {
            ShareCmd::Show => {
                let cfg = Config::load_or_create(&Config::default_path())?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&cfg.share)?);
                } else {
                    let s = &cfg.share;
                    println!("\x1b[1mbifrost share limits\x1b[0m  (node={})", cfg.node_name);
                    println!("  GPU sharing:        {}", if s.allow_gpu { "on" } else { "off" });
                    println!(
                        "  CPU scheduling:     {}",
                        if s.cpu_idle {
                            "SCHED_IDLE (cpu.idle=1, yields ~90%+ to owner)".into()
                        } else {
                            format!("CPUWeight={} (~{:.1}% vs owner 100)", s.cpu_weight, 100.0 * s.cpu_weight as f64 / (100.0 + s.cpu_weight as f64))
                        }
                    );
                    println!("  Max CPUs:           {}", s.max_cpus.map(|c| format!("{c:.1} cores")).unwrap_or_else(|| "unlimited (idle-only burst)".into()));
                    println!("  Max RAM (slice):    {}", s.max_ram_mb.map(|m| format!("{m} MiB")).unwrap_or_else(|| "unlimited".into()));
                    println!("  Max VRAM (dmem):    {}", s.max_vram_mb.map(|m| format!("{m} MiB")).unwrap_or_else(|| format!("{:.0}% of VRAM", cfg.cgroup.guest_vram_max_ratio * 100.0)));
                    println!("  Owner VRAM reserve: {}", s.owner_vram_reserve_mb.map(|m| format!("{m} MiB")).unwrap_or_else(|| format!("{:.0}% of VRAM", cfg.cgroup.owner_vram_low_ratio * 100.0)));
                    println!("  Max disk / guest:   {} MiB", s.max_disk_mb);
                    println!("  Max concurrent jobs: {}", s.max_concurrent_jobs);
                    println!("  Read-only rootfs:   {}", s.read_only_rootfs);
                }
            }
            ShareCmd::Set {
                gpu,
                cpu_weight,
                max_cpus,
                max_ram,
                max_vram,
                owner_vram_reserve,
                max_disk,
                max_jobs,
                read_only_rootfs,
            } => {
                let path = Config::default_path();
                let mut cfg = Config::load_or_create(&path)?;
                if let Some(v) = gpu {
                    cfg.share.allow_gpu = v;
                }
                if let Some(v) = cpu_weight {
                    cfg.share.cpu_idle = false;
                    cfg.share.cpu_weight = v.clamp(1, 10000);
                    cfg.cgroup.guest_cpu_weight = cfg.share.cpu_weight;
                }
                if let Some(s) = max_cpus {
                    cfg.share.max_cpus = parse_opt_f32(&s)?;
                }
                if let Some(s) = max_ram {
                    cfg.share.max_ram_mb = parse_opt_size_mb(&s)?;
                }
                if let Some(s) = max_vram {
                    cfg.share.max_vram_mb = parse_opt_size_mb(&s)?;
                }
                if let Some(s) = owner_vram_reserve {
                    cfg.share.owner_vram_reserve_mb = parse_opt_size_mb(&s)?;
                }
                if let Some(s) = max_disk {
                    cfg.share.max_disk_mb = parse_size_mb(&s)?;
                }
                if let Some(v) = max_jobs {
                    cfg.share.max_concurrent_jobs = v;
                }
                if let Some(v) = read_only_rootfs {
                    cfg.share.read_only_rootfs = v;
                }
                cfg.save(&path)?;

                let slice_path = env::home_dir().join(".config/systemd/user/bifrost.slice");
                if let Some(parent) = slice_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(&slice_path, render_guest_slice_unit(&cfg.share))?;
                let _ = Command::new("systemctl")
                    .args(["--user", "daemon-reload"])
                    .status();
                println!("Updated share limits in {} and reloaded {}", path.display(), slice_path.display());
                println!("  Restart bifrostd to apply live daemon caps (`systemctl --user restart bifrostd`).");
            }
        },
        Cmd::Tailscale { action } => match action.unwrap_or(TailscaleCmd::Status) {
            TailscaleCmd::Status => {
                let cfg = Config::load_or_create(&Config::default_path())?;
                let ts = inspect_tailscale();
                let (bound, mode) = resolve_bind_addr(&cfg.listen_addr, 7420);
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "tailscale": ts,
                            "configured_listen": cfg.listen_addr,
                            "resolved_bind": bound,
                            "bind_mode": mode
                        }))?
                    );
                } else {
                    println!("\x1b[1mbifrost tailscale\x1b[0m");
                    println!("  CLI installed: {}", ts.cli_installed);
                    println!("  Tailscale IP:  {}", ts.interface_ipv4.as_deref().unwrap_or("not active"));
                    if let Some(dns) = ts.dns_name {
                        println!("  MagicDNS:      {dns}");
                    }
                    println!("  Listen config: {} -> {} ({mode})", cfg.listen_addr, bound);
                    if mode == "all-interfaces" {
                        println!("  \x1b[33mwarning:\x1b[0m listening on 0.0.0.0! Run `bifrost tailscale setup` to restrict to Tailscale only.");
                    }
                }
            }
            TailscaleCmd::Setup { port } => {
                let path = Config::default_path();
                let mut cfg = Config::load_or_create(&path)?;
                cfg.listen_addr = format!("tailscale:{port}");
                cfg.save(&path)?;
                let ts = inspect_tailscale();
                println!("Configured listen_addr = \"tailscale:{port}\" in {}", path.display());
                if let Some(ip) = ts.interface_ipv4 {
                    println!("  Detected Tailscale IPv4: {ip} (bifrostd will bind ONLY to {ip}:{port})");
                } else {
                    println!("  Tailscale is not active yet — bifrostd will safely stay on 127.0.0.1:{port} until Tailscale is up.");
                    if env::is_atomic_fedora() {
                        println!("\n  Atomic Fedora Tailscale quickstart:");
                        println!("    1. curl -fsSL https://pkgs.tailscale.com/stable/fedora/tailscale.repo | sudo tee /etc/yum.repos.d/tailscale.repo");
                        println!("    2. rpm-ostree install tailscale && systemctl reboot");
                        println!("    3. sudo systemctl enable --now tailscaled && sudo tailscale up --advertise-tags=tag:bifrost");
                    } else {
                        println!("\n  Linux Tailscale quickstart:");
                        println!("    curl -fsSL https://tailscale.com/install.sh | sh");
                        println!("    sudo tailscale up --advertise-tags=tag:bifrost");
                    }
                }
                println!("\n  Least-privilege Tailscale ACL (paste in Admin Console -> Access Controls):");
                println!("{}", generate_acl_policy(port));
            }
            TailscaleCmd::Acl { port } => {
                println!("{}", generate_acl_policy(port));
            }
        },
        Cmd::Jobs { action } => match action.unwrap_or(JobsCmd::List) {
            JobsCmd::List => {
                let resp = client::send_ipc(sock, &IpcRequest::ListJobs)?;
                match resp {
                    IpcResponse::Jobs(jobs) => {
                        if cli.json {
                            println!("{}", serde_json::to_string_pretty(&jobs)?);
                        } else {
                            ui::print_jobs(&jobs);
                        }
                    }
                    IpcResponse::Error { error } => bail!(error),
                    other => bail!("unexpected response: {other:?}"),
                }
            }
            JobsCmd::Stop { job_id } => {
                let resp = client::send_ipc(sock, &IpcRequest::StopJob { job_id })?;
                match resp {
                    IpcResponse::Job(job) => {
                        if cli.json {
                            println!("{}", serde_json::to_string_pretty(&job)?);
                        } else {
                            println!("Stopped {}", job.id);
                        }
                    }
                    IpcResponse::Error { error } => bail!(error),
                    other => bail!("unexpected response: {other:?}"),
                }
            }
        },
        Cmd::Env { format, gpu } => match format {
            EnvFormat::Shell => {
                for (k, v) in env::shell_exports() {
                    println!("export {k}={v}");
                }
            }
            EnvFormat::Podman | EnvFormat::Docker => {
                println!("{}", env::container_flags(gpu).join(" "));
            }
            EnvFormat::Flatpak => {
                println!("{}", env::flatpak_flags().join(" "));
            }
        },
        Cmd::Install {
            layer_so,
            flatpak,
            systemd,
            dmem_dropin,
        } => {
            install::run_install(layer_so, flatpak, systemd, dmem_dropin)?;
        }
        Cmd::Doctor => {
            install::run_doctor()?;
        }
        Cmd::Mcp => {
            mcp::serve_mcp_stdio(sock)?;
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn render_status_resp(resp: IpcResponse, json_out: bool) -> Result<()> {
    match resp {
        IpcResponse::Status(st) => {
            if json_out {
                println!("{}", serde_json::to_string_pretty(&st)?);
            } else {
                ui::print_status(&st);
            }
            Ok(())
        }
        IpcResponse::Error { error } => bail!(error),
        other => bail!("unexpected response: {other:?}"),
    }
}

fn exec_wrap(cpu_weight: u32, memory_max_mb: Option<u64>, command: &[String]) -> Result<u8> {
    let mut final_cmd = command.to_vec();
    if final_cmd.first().map(String::as_str) == Some("flatpak")
        && final_cmd.get(1).map(String::as_str) == Some("run")
    {
        let mut injected = vec!["flatpak".into(), "run".into()];
        injected.extend(env::flatpak_flags());
        injected.extend_from_slice(&final_cmd[2..]);
        final_cmd = injected;
    }

    let status = if env::cmd_exists("systemd-run") {
        let mut c = Command::new("systemd-run");
        c.arg("--user")
            .arg("--scope")
            .arg("--quiet")
            .arg("--slice=bifrost.slice")
            .arg("-p")
            .arg(format!("CPUWeight={cpu_weight}"));
        if let Some(mem) = memory_max_mb {
            c.arg("-p").arg(format!("MemoryMax={mem}M"));
        }
        c.arg("--").args(&final_cmd);
        for (k, v) in env::shell_exports() {
            c.env(k, v);
        }
        c.status()?
    } else {
        let mut c = Command::new(&final_cmd[0]);
        c.args(&final_cmd[1..]);
        for (k, v) in env::shell_exports() {
            c.env(k, v);
        }
        c.status()?
    };

    Ok(status.code().unwrap_or(1) as u8)
}

fn parse_duration_sec(s: &str) -> Result<u64> {
    let s = s.trim();
    if let Some(v) = s.strip_suffix('s') {
        return Ok(v.parse::<u64>()?);
    }
    if let Some(v) = s.strip_suffix('m') {
        return Ok(v.parse::<u64>()? * 60);
    }
    if let Some(v) = s.strip_suffix('h') {
        return Ok(v.parse::<u64>()? * 3600);
    }
    Ok(s.parse::<u64>()?)
}

fn parse_size_mb(s: &str) -> Result<u64> {
    let up = s.trim().to_ascii_uppercase();
    if let Some(v) = up.strip_suffix("GIB").or_else(|| up.strip_suffix("GB")).or_else(|| up.strip_suffix('G')) {
        return Ok((v.parse::<f64>()? * 1024.0).round() as u64);
    }
    if let Some(v) = up.strip_suffix("MIB").or_else(|| up.strip_suffix("MB")).or_else(|| up.strip_suffix('M')) {
        return Ok(v.parse::<u64>()?);
    }
    Ok(up.parse::<u64>()?)
}

fn parse_opt_size_mb(s: &str) -> Result<Option<u64>> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("unlimited") || t.eq_ignore_ascii_case("none") || t == "0" {
        return Ok(None);
    }
    Ok(Some(parse_size_mb(t)?))
}

fn parse_opt_f32(s: &str) -> Result<Option<f32>> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("unlimited") || t.eq_ignore_ascii_case("none") || t == "0" {
        return Ok(None);
    }
    Ok(Some(t.parse::<f32>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations_and_sizes() {
        assert_eq!(parse_duration_sec("45s").unwrap(), 45);
        assert_eq!(parse_duration_sec("30m").unwrap(), 1800);
        assert_eq!(parse_duration_sec("2h").unwrap(), 7200);
        assert_eq!(parse_duration_sec("120").unwrap(), 120);
        assert_eq!(parse_size_mb("16G").unwrap(), 16384);
        assert_eq!(parse_size_mb("2048M").unwrap(), 2048);
        assert_eq!(parse_opt_size_mb("unlimited").unwrap(), None);
    }
}
