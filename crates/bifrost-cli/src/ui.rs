use bifrost_core::protocol::{ControlPolicy, JobRecord, JobState, NodeStatus, PeerProbe};
use bifrost_core::shm::GpuMode;
use bifrost_core::telemetry::ClientRole;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const CYAN: &str = "\x1b[36m";
const BLUE: &str = "\x1b[34m";

pub fn format_bytes(b: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if b as f64 >= GIB {
        format!("{:.1} GiB", b as f64 / GIB)
    } else {
        format!("{:.0} MiB", b as f64 / MIB)
    }
}

fn mode_badge(mode: GpuMode) -> String {
    match mode {
        GpuMode::Run => format!("{BOLD}{GREEN}RUN{RESET}"),
        GpuMode::Throttle => format!("{BOLD}{YELLOW}THROTTLE{RESET}"),
        GpuMode::Pause => format!("{BOLD}{RED}PAUSE{RESET}"),
    }
}

fn bar(pct: f32, width: usize) -> String {
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f32).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("{CYAN}{}{DIM}{}{RESET}", "█".repeat(filled), "░".repeat(empty))
}

pub fn print_status(st: &NodeStatus) {
    let policy_str = match &st.policy {
        ControlPolicy::Auto => format!("{BLUE}auto{RESET}"),
        ControlPolicy::Manual { .. } => format!("{YELLOW}manual{RESET}"),
    };
    let os_tag = if st.is_atomic_fedora { " · Atomic Fedora" } else { "" };
    println!(
        "{BOLD}bifrost{RESET} {DIM}v{}{}{RESET}  node={BOLD}{}{RESET}  mode={} ({})  headroom={BOLD}{:.0}/100{RESET}",
        st.version, os_tag, st.node_name, mode_badge(st.shm.mode), policy_str, st.headroom_score
    );
    println!("  {DIM}reason:{RESET} {}  {DIM}(seq={}, throttle={}ms){RESET}", st.reason, st.shm.seq, st.shm.throttle_delay_us / 1000);

    let mem_pct = if st.memory.total_bytes > 0 {
        (st.memory.used_bytes as f32 / st.memory.total_bytes as f32) * 100.0
    } else {
        0.0
    };
    println!(
        "  CPU   {}  {:5.1}%  ({} cores, load {:.2})",
        bar(st.cpu.busy_pct, 18),
        st.cpu.busy_pct,
        st.cpu.cores,
        st.cpu.load_1m
    );
    println!(
        "  RAM   {}  {:5.1}%  ({} / {}, avail {})",
        bar(mem_pct, 18),
        mem_pct,
        format_bytes(st.memory.used_bytes),
        format_bytes(st.memory.total_bytes),
        format_bytes(st.memory.available_bytes)
    );

    for gpu in &st.gpus {
        let vram_pct = if gpu.vram_total_bytes > 0 {
            (gpu.vram_used_bytes as f32 / gpu.vram_total_bytes as f32) * 100.0
        } else {
            0.0
        };
        println!(
            "  GPU   {}  {:3}%    {} {} [{}] VRAM {} / {} ({:.0}%)",
            bar(gpu.busy_pct as f32, 18),
            gpu.busy_pct,
            gpu.vendor,
            gpu.card,
            gpu.pci_slot,
            format_bytes(gpu.vram_used_bytes),
            format_bytes(gpu.vram_total_bytes),
            vram_pct
        );
    }

    let dmem_state = if st.cgroup.user_slice_has_dmem {
        format!("{GREEN}delegated{RESET}")
    } else if st.cgroup.kernel_has_dmem {
        format!("{YELLOW}kernel ok (root only — run `bifrost install --dmem-dropin`){RESET}")
    } else {
        format!("{DIM}unavailable{RESET}")
    };
    println!("  dmem  {dmem_state}  {DIM}jobs={}{RESET}", st.active_jobs);

    if !st.gpu_clients.is_empty() {
        println!("\n  {BOLD}GPU clients{RESET}");
        for c in st.gpu_clients.iter().take(8) {
            let role = match c.role {
                ClientRole::Owner => format!("{BLUE}owner{RESET}"),
                ClientRole::OwnerFlatpak => format!("{BLUE}flatpak{RESET}"),
                ClientRole::Guest => format!("{GREEN}guest{RESET}"),
            };
            println!(
                "    pid {:<7} {:<16} {:<16} VRAM {}",
                c.pid,
                c.comm,
                role,
                format_bytes(c.vram_bytes)
            );
        }
    }
}

pub fn print_peers(peers: &[PeerProbe]) {
    if peers.is_empty() {
        println!("{DIM}No peers configured. Add one with `bifrost peers add <name> <url> <token>`.{RESET}");
        return;
    }
    println!("{BOLD}{:<16} {:<10} {:<10} {:<10} {:<12} {}{RESET}", "NODE", "STATE", "MODE", "HEADROOM", "LATENCY", "URL");
    for p in peers {
        if p.reachable {
            let mode = p
                .status
                .as_ref()
                .map(|s| mode_badge(s.shm.mode))
                .unwrap_or_else(|| "-".into());
            let score = p
                .status
                .as_ref()
                .map(|s| format!("{:.0}/100", s.headroom_score))
                .unwrap_or_else(|| "-".into());
            let lat = p
                .latency_ms
                .map(|ms| format!("{ms}ms"))
                .unwrap_or_else(|| "-".into());
            println!(
                "{:<16} {GREEN}{:<10}{RESET} {:<19} {:<10} {:<12} {}",
                p.name, "online", mode, score, lat, p.url
            );
        } else {
            println!(
                "{:<16} {RED}{:<10}{RESET} {:<10} {:<10} {:<12} {} {DIM}({}){RESET}",
                p.name,
                "offline",
                "-",
                "-",
                "-",
                p.url,
                p.error.as_deref().unwrap_or("unreachable")
            );
        }
    }
}

pub fn print_jobs(jobs: &[JobRecord]) {
    if jobs.is_empty() {
        println!("{DIM}No jobs recorded.{RESET}");
        return;
    }
    println!("{BOLD}{:<16} {:<10} {:<10} {:<10} {:<5} {}{RESET}", "JOB ID", "NODE", "OWNER", "STATE", "GPU", "COMMAND");
    for j in jobs {
        let st = match j.state {
            JobState::Running => format!("{CYAN}running{RESET}"),
            JobState::Completed => format!("{GREEN}done{RESET}"),
            JobState::Failed => format!("{RED}failed{RESET}"),
            JobState::Stopped => format!("{YELLOW}stopped{RESET}"),
        };
        println!(
            "{:<16} {:<10} {:<10} {:<19} {:<5} {}",
            j.id,
            j.node,
            j.owner,
            st,
            if j.gpu { "yes" } else { "no" },
            j.command.join(" ")
        );
    }
}
