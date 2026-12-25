use crate::state::{AppState, unix_now};
use bifrost_core::cgroup::{inspect_cgroups, primary_vram_region, write_dmem_limit};
use bifrost_core::protocol::{ControlPolicy, JobState, NodeStatus, compute_headroom_score};
use bifrost_core::shm::GpuMode;
use bifrost_core::telemetry::{
    ClientRole, CpuTimes, compute_cpu_telemetry, read_cpu_times, read_gpus, read_memory_telemetry,
    scan_gpu_clients,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info};

pub async fn run_governor(state: Arc<AppState>) {
    let mut prev_cpu: Option<CpuTimes> = read_cpu_times();
    let mut prev_client_ns: HashMap<i32, u64> = HashMap::new();
    let mut prev_tick = Instant::now();
    let mut last_owner_busy: Option<Instant> = None;
    let mut last_mode = state.shm.snapshot().mode;
    let mut dmem_applied = false;

    loop {
        let cfg = state.config.read().await.clone();
        let poll = Duration::from_millis(cfg.governor.poll_interval_ms.max(100));
        tokio::time::sleep(poll).await;

        let now = Instant::now();
        let dt_ns = now.duration_since(prev_tick).as_nanos().max(1) as f64;
        prev_tick = now;

        let curr_cpu = read_cpu_times();
        let cpu = compute_cpu_telemetry(prev_cpu, curr_cpu);
        prev_cpu = curr_cpu;

        let memory = read_memory_telemetry();
        let gpus = read_gpus();
        let clients = scan_gpu_clients(&cfg.cgroup.guest_slice);
        let cgroup = inspect_cgroups(&cfg.cgroup.guest_slice);

        if cgroup.guest_slice_exists {
            let idle_val = if cfg.share.cpu_idle { "1\n" } else { "0\n" };
            let _ = std::fs::write(Path::new(&cgroup.guest_slice_path).join("cpu.idle"), idle_val);
        }

        if !dmem_applied && cgroup.user_slice_has_dmem && cgroup.guest_slice_exists
            && let Some(region) = primary_vram_region()
        {
            let max_bytes = cfg
                .share
                .max_vram_mb
                .map(|mb| (mb * 1024 * 1024).min(region.capacity_bytes))
                .unwrap_or_else(|| (region.capacity_bytes as f64 * cfg.cgroup.guest_vram_max_ratio) as u64);
            let low_bytes = cfg
                .share
                .owner_vram_reserve_mb
                .map(|mb| (mb * 1024 * 1024).min(region.capacity_bytes))
                .unwrap_or_else(|| (region.capacity_bytes as f64 * cfg.cgroup.owner_vram_low_ratio) as u64);
            let _ = write_dmem_limit(Path::new(&cgroup.guest_slice_path), "dmem.max", &region.name, max_bytes);
            let _ = write_dmem_limit(Path::new(&cgroup.user_slice_path), "dmem.low", &region.name, low_bytes);
            dmem_applied = true;
        }

        let mut next_client_ns = HashMap::with_capacity(clients.len());
        let mut owner_max_pct = 0.0f64;
        let mut owner_trigger: Option<String> = None;
        let mut owner_heavy_vram = false;

        for c in &clients {
            let total_ns = c.gfx_ns.saturating_add(c.compute_ns);
            next_client_ns.insert(c.pid, total_ns);

            if c.role == ClientRole::Guest {
                continue;
            }
            let delta_ns = prev_client_ns
                .get(&c.pid)
                .map(|prev| total_ns.saturating_sub(*prev))
                .unwrap_or(0);
            let pct = (delta_ns as f64 / dt_ns) * 100.0;
            let is_compositor = cfg
                .governor
                .ignored_compositors
                .iter()
                .any(|ignored| ignored == &c.comm);

            if is_compositor && pct < cfg.governor.owner_pause_busy_pct as f64 {
                continue;
            }

            let vram_mb = c.vram_bytes / (1024 * 1024);
            if vram_mb >= cfg.governor.owner_pause_vram_mb && pct >= 4.0 {
                owner_heavy_vram = true;
            }
            if pct > owner_max_pct {
                owner_max_pct = pct;
                owner_trigger = Some(format!("{} (pid {}, {:.0}% GPU, {} MiB)", c.comm, c.pid, pct, vram_mb));
            }
        }
        prev_client_ns = next_client_ns;

        let mut policy = state.policy.read().await.clone();
        if let ControlPolicy::Manual {
            expires_at_unix: Some(exp),
            ..
        } = policy
            && unix_now() >= exp
        {
            info!("manual policy expired, returning to auto");
            policy = ControlPolicy::Auto;
            *state.policy.write().await = ControlPolicy::Auto;
        }

        let (desired_mode, delay_us, reason) = match &policy {
            ControlPolicy::Manual {
                mode,
                throttle_delay_us,
                reason,
                ..
            } => (
                *mode,
                *throttle_delay_us,
                reason
                    .clone()
                    .unwrap_or_else(|| format!("manual {}", mode.as_str())),
            ),
            ControlPolicy::Auto => {
                if owner_heavy_vram || owner_max_pct >= cfg.governor.owner_pause_busy_pct as f64 {
                    last_owner_busy = Some(now);
                    (
                        GpuMode::Pause,
                        cfg.governor.throttle_delay_us,
                        format!(
                            "owner active: {}",
                            owner_trigger.unwrap_or_else(|| "gpu workload".into())
                        ),
                    )
                } else if owner_max_pct >= cfg.governor.owner_throttle_busy_pct as f64 {
                    last_owner_busy = Some(now);
                    (
                        GpuMode::Throttle,
                        cfg.governor.throttle_delay_us,
                        format!(
                            "owner light GPU: {}",
                            owner_trigger.unwrap_or_else(|| "desktop".into())
                        ),
                    )
                } else if let Some(last) = last_owner_busy
                    && now.duration_since(last) < Duration::from_secs(cfg.governor.resume_cooldown_sec)
                {
                    let rem = cfg
                        .governor
                        .resume_cooldown_sec
                        .saturating_sub(now.duration_since(last).as_secs());
                    (
                        last_mode,
                        cfg.governor.throttle_delay_us,
                        format!("cooldown ({rem}s remaining)"),
                    )
                } else {
                    (GpuMode::Run, cfg.governor.throttle_delay_us, "host idle".into())
                }
            }
        };

        let shm_snap = if desired_mode != last_mode
            || state.shm.snapshot().throttle_delay_us != delay_us
            || state.shm.snapshot().force_low_priority != cfg.governor.force_low_priority
        {
            info!(
                from = last_mode.as_str(),
                to = desired_mode.as_str(),
                reason = %reason,
                "gpu mode changed"
            );
            last_mode = desired_mode;
            state
                .shm
                .set_state(desired_mode, delay_us, cfg.governor.force_low_priority)
        } else {
            debug!(mode = desired_mode.as_str(), owner_max_pct, "tick");
            state.shm.snapshot()
        };

        let active_jobs = state
            .jobs
            .read()
            .await
            .values()
            .filter(|j| j.record.state == JobState::Running)
            .count();
        let headroom_score = compute_headroom_score(&cpu, &memory, &gpus, shm_snap.mode, active_jobs);

        let node_status = NodeStatus {
            node_name: cfg.node_name,
            version: env!("CARGO_PKG_VERSION").to_string(),
            is_atomic_fedora: bifrost_core::env::is_atomic_fedora(),
            policy,
            shm: shm_snap,
            reason,
            cpu,
            memory,
            gpus,
            gpu_clients: clients,
            cgroup,
            active_jobs,
            headroom_score,
        };
        *state.status.write().await = node_status;
    }
}
