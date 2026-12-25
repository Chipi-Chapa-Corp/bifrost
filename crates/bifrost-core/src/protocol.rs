use crate::cgroup::CgroupStatus;
use crate::shm::{GpuMode, ShmSnapshot};
use crate::telemetry::{CpuTelemetry, GpuClient, GpuTelemetry, MemoryTelemetry};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ControlPolicy {
    Auto,
    Manual {
        mode: GpuMode,
        throttle_delay_us: u32,
        reason: Option<String>,
        expires_at_unix: Option<u64>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeStatus {
    pub node_name: String,
    pub version: String,
    pub is_atomic_fedora: bool,
    pub policy: ControlPolicy,
    pub shm: ShmSnapshot,
    pub reason: String,
    pub cpu: CpuTelemetry,
    pub memory: MemoryTelemetry,
    pub gpus: Vec<GpuTelemetry>,
    pub gpu_clients: Vec<GpuClient>,
    pub cgroup: CgroupStatus,
    pub active_jobs: usize,
    pub headroom_score: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerProbe {
    pub name: String,
    pub url: String,
    pub tags: Vec<String>,
    pub reachable: bool,
    pub latency_ms: Option<u64>,
    pub status: Option<NodeStatus>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub node: String,
    pub owner: String,
    pub command: Vec<String>,
    pub image: Option<String>,
    pub gpu: bool,
    pub state: JobState,
    pub exit_code: Option<i32>,
    pub started_at_unix: u64,
    pub finished_at_unix: Option<u64>,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunJobRequest {
    pub command: Vec<String>,
    pub image: Option<String>,
    pub cwd: Option<String>,
    pub gpu: bool,
    pub cpu_weight: Option<u32>,
    pub memory_max_mb: Option<u64>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    SetAuto,
    SetMode {
        mode: GpuMode,
        throttle_delay_us: Option<u32>,
        reason: Option<String>,
        ttl_sec: Option<u64>,
    },
    ProbePeers,
    ListJobs,
    RunJob {
        target_node: Option<String>,
        request: RunJobRequest,
    },
    StopJob {
        job_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ok", rename_all = "snake_case")]
pub enum IpcResponse {
    Status(NodeStatus),
    Peers(Vec<PeerProbe>),
    Jobs(Vec<JobRecord>),
    Job(JobRecord),
    Ack { message: String },
    Error { error: String },
}

pub fn compute_headroom_score(
    cpu: &CpuTelemetry,
    mem: &MemoryTelemetry,
    gpus: &[GpuTelemetry],
    mode: GpuMode,
    active_jobs: usize,
) -> f32 {
    let cpu_free = (100.0 - cpu.busy_pct).clamp(0.0, 100.0);
    let mem_free_pct = if mem.total_bytes > 0 {
        (mem.available_bytes as f32 / mem.total_bytes as f32) * 100.0
    } else {
        0.0
    };
    let gpu_free = gpus
        .first()
        .map(|g| (100u32.saturating_sub(g.busy_pct)) as f32)
        .unwrap_or(50.0);

    let mode_multiplier = match mode {
        GpuMode::Run => 1.0,
        GpuMode::Throttle => 0.55,
        GpuMode::Pause => 0.15,
    };
    let job_penalty = (active_jobs as f32 * 8.0).min(40.0);
    let raw = (cpu_free * 0.4 + mem_free_pct * 0.3 + gpu_free * 0.3) * mode_multiplier - job_penalty;
    raw.clamp(0.0, 100.0)
}
