use bifrost_core::cgroup::inspect_cgroups;
use bifrost_core::config::Config;
use bifrost_core::env;
use bifrost_core::protocol::{ControlPolicy, JobRecord, NodeStatus, compute_headroom_score};
use bifrost_core::shm::{GpuMode, ShmWriter};
use bifrost_core::telemetry::{
    compute_cpu_telemetry, read_cpu_times, read_gpus, read_memory_telemetry, scan_gpu_clients,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

pub struct RunningJob {
    pub record: JobRecord,
    pub pid: Option<u32>,
}

pub struct AppState {
    pub config: RwLock<Config>,
    pub shm_dir: PathBuf,
    pub shm: ShmWriter,
    pub policy: RwLock<ControlPolicy>,
    pub status: RwLock<NodeStatus>,
    pub jobs: RwLock<HashMap<String, RunningJob>>,
}

impl AppState {
    pub fn new(config: Config, shm_dir: PathBuf, shm: ShmWriter) -> Arc<Self> {
        let initial_shm = shm.snapshot();
        let cgroup = inspect_cgroups(&config.cgroup.guest_slice);
        let cpu = compute_cpu_telemetry(None, read_cpu_times());
        let memory = read_memory_telemetry();
        let gpus = read_gpus();
        let gpu_clients = scan_gpu_clients(&config.cgroup.guest_slice);
        let headroom_score = compute_headroom_score(&cpu, &memory, &gpus, initial_shm.mode, 0);
        let status = NodeStatus {
            node_name: config.node_name.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            is_atomic_fedora: env::is_atomic_fedora(),
            policy: ControlPolicy::Auto,
            shm: initial_shm,
            reason: "host idle".into(),
            cpu,
            memory,
            gpus,
            gpu_clients,
            cgroup,
            active_jobs: 0,
            headroom_score,
        };

        Arc::new(Self {
            config: RwLock::new(config),
            shm_dir,
            shm,
            policy: RwLock::new(ControlPolicy::Auto),
            status: RwLock::new(status),
            jobs: RwLock::new(HashMap::new()),
        })
    }

    pub async fn set_manual(
        &self,
        mode: GpuMode,
        throttle_delay_us: Option<u32>,
        reason: Option<String>,
        ttl_sec: Option<u64>,
    ) -> NodeStatus {
        let cfg = self.config.read().await.clone();
        let delay = throttle_delay_us.unwrap_or(cfg.governor.throttle_delay_us);
        let expires_at_unix = ttl_sec.map(|s| unix_now() + s);
        let policy = ControlPolicy::Manual {
            mode,
            throttle_delay_us: delay,
            reason: reason.clone(),
            expires_at_unix,
        };
        *self.policy.write().await = policy.clone();
        let snap = self.shm.set_state(mode, delay, cfg.governor.force_low_priority);
        let mut status = self.status.write().await;
        status.policy = policy;
        status.shm = snap;
        status.reason = reason.unwrap_or_else(|| format!("manual {}", mode.as_str()));
        status.clone()
    }

    pub async fn set_auto(&self) -> NodeStatus {
        *self.policy.write().await = ControlPolicy::Auto;
        let mut status = self.status.write().await;
        status.policy = ControlPolicy::Auto;
        status.reason = "auto governor".into();
        status.clone()
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
