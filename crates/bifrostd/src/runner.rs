use crate::state::{AppState, RunningJob, unix_now};
use anyhow::{Result, bail};
use bifrost_core::env;
use bifrost_core::protocol::{JobRecord, JobState, RunJobRequest};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use uuid::Uuid;

const MAX_TAIL_BYTES: usize = 64 * 1024;

pub async fn start_local_job(state: Arc<AppState>, req: RunJobRequest) -> Result<JobRecord> {
    if req.command.is_empty() {
        bail!("command cannot be empty");
    }

    let cfg = state.config.read().await.clone();
    let job_id = format!("job_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let cpu_weight = req.cpu_weight.unwrap_or(cfg.cgroup.guest_cpu_weight);

    let mut cmd = if let Some(image) = &req.image {
        let runtime = if env::cmd_exists("podman") {
            "podman"
        } else if env::cmd_exists("docker") {
            "docker"
        } else {
            bail!("neither podman nor docker is available for image execution");
        };

        let mut c = Command::new(runtime);
        c.arg("run").arg("--rm").arg("--name").arg(format!("bifrost-{job_id}"));
        for flag in env::container_flags(req.gpu) {
            c.arg(flag);
        }
        if let Some(mem_mb) = req.memory_max_mb {
            c.arg("--memory").arg(format!("{mem_mb}m"));
        }
        if let Some(cwd) = &req.cwd {
            c.arg("-v").arg(format!("{cwd}:/workspace")).arg("-w").arg("/workspace");
        }
        for (k, v) in &req.env {
            c.arg("-e").arg(format!("{k}={v}"));
        }
        c.arg(image);
        for arg in &req.command {
            c.arg(arg);
        }
        c
    } else if env::cmd_exists("systemd-run") {
        let mut c = Command::new("systemd-run");
        c.arg("--user")
            .arg("--scope")
            .arg("--quiet")
            .arg(format!("--slice={}", cfg.cgroup.guest_slice))
            .arg("-p")
            .arg(format!("CPUWeight={cpu_weight}"));
        if let Some(mem_mb) = req.memory_max_mb {
            c.arg("-p").arg(format!("MemoryMax={mem_mb}M"));
        }
        c.arg("--");
        for arg in &req.command {
            c.arg(arg);
        }
        if let Some(cwd) = &req.cwd {
            c.current_dir(cwd);
        }
        for (k, v) in env::shell_exports() {
            c.env(k, v);
        }
        for (k, v) in &req.env {
            c.env(k, v);
        }
        c
    } else {
        let mut c = Command::new(&req.command[0]);
        for arg in &req.command[1..] {
            c.arg(arg);
        }
        if let Some(cwd) = &req.cwd {
            c.current_dir(cwd);
        }
        for (k, v) in env::shell_exports() {
            c.env(k, v);
        }
        for (k, v) in &req.env {
            c.env(k, v);
        }
        c
    };

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let pid = child.id();

    let record = JobRecord {
        id: job_id.clone(),
        node: cfg.node_name.clone(),
        command: req.command.clone(),
        image: req.image.clone(),
        gpu: req.gpu,
        state: JobState::Running,
        exit_code: None,
        started_at_unix: unix_now(),
        finished_at_unix: None,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
    };

    state.jobs.write().await.insert(
        job_id.clone(),
        RunningJob {
            record: record.clone(),
            pid,
        },
    );

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let st_bg = Arc::clone(&state);
    let id_bg = job_id.clone();

    tokio::spawn(async move {
        let (out_res, err_res, status_res) = tokio::join!(
            read_tail(stdout),
            read_tail(stderr),
            child.wait()
        );
        let mut jobs = st_bg.jobs.write().await;
        if let Some(entry) = jobs.get_mut(&id_bg) {
            entry.pid = None;
            entry.record.stdout_tail = out_res;
            entry.record.stderr_tail = err_res;
            entry.record.finished_at_unix = Some(unix_now());
            if entry.record.state != JobState::Stopped {
                match status_res {
                    Ok(exit) => {
                        entry.record.exit_code = exit.code();
                        entry.record.state = if exit.success() {
                            JobState::Completed
                        } else {
                            JobState::Failed
                        };
                    }
                    Err(_) => {
                        entry.record.state = JobState::Failed;
                    }
                }
            }
        }
    });

    Ok(record)
}

pub async fn stop_local_job(state: &AppState, job_id: &str) -> Result<JobRecord> {
    let mut jobs = state.jobs.write().await;
    let Some(entry) = jobs.get_mut(job_id) else {
        bail!("job not found: {job_id}");
    };
    if let Some(pid) = entry.pid {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    entry.record.state = JobState::Stopped;
    entry.record.finished_at_unix = Some(unix_now());
    Ok(entry.record.clone())
}

async fn read_tail<R: AsyncRead + Unpin>(stream: Option<R>) -> String {
    let Some(mut s) = stream else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = s.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_TAIL_BYTES {
            let excess = buf.len() - MAX_TAIL_BYTES;
            buf.drain(..excess);
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}
