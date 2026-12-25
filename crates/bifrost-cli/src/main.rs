mod client;
mod install;
mod mcp;
mod ui;

use anyhow::{Result, bail};
use bifrost_core::config::{Config, PeerConfig};
use bifrost_core::env;
use bifrost_core::protocol::{IpcRequest, IpcResponse, RunJobRequest};
use bifrost_core::shm::GpuMode;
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
    /// Manage and probe mesh peers
    Peers {
        #[command(subcommand)]
        action: Option<PeersCmd>,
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
    Token,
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
            PeersCmd::Token => {
                let cfg = Config::load_or_create(&Config::default_path())?;
                println!("{}", cfg.auth_token);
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
            .arg("--slice=bifrost-guest.slice")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_sec("45s").unwrap(), 45);
        assert_eq!(parse_duration_sec("30m").unwrap(), 1800);
        assert_eq!(parse_duration_sec("2h").unwrap(), 7200);
        assert_eq!(parse_duration_sec("120").unwrap(), 120);
    }
}
