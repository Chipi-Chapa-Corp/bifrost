use crate::mesh::{probe_all_peers, run_job_on_peer, select_best_peer};
use crate::runner::{start_local_job, stop_local_job};
use crate::state::AppState;
use anyhow::{Context, Result};
use bifrost_core::protocol::{IpcRequest, IpcResponse, JobRecord};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tracing::{info, warn};

pub async fn serve_ipc(state: Arc<AppState>, sock_path: &Path) -> Result<()> {
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if sock_path.exists() {
        let _ = fs::remove_file(sock_path);
    }
    let listener = UnixListener::bind(sock_path)
        .with_context(|| format!("bind unix socket {}", sock_path.display()))?;
    let _ = fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600));
    info!(socket = %sock_path.display(), "IPC socket listening");

    loop {
        let (stream, _) = listener.accept().await?;
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            if let Err(e) = handle_client(st, stream).await {
                warn!(error = %e, "IPC client error");
            }
        });
    }
}

async fn handle_client(state: Arc<AppState>, stream: UnixStream) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<IpcRequest>(&line) {
            Ok(req) => dispatch(Arc::clone(&state), req).await,
            Err(e) => IpcResponse::Error {
                error: format!("invalid request: {e}"),
            },
        };
        let encoded = serde_json::to_string(&resp)?;
        writer.write_all(encoded.as_bytes()).await?;
        writer.write_all(b"\n").await?;
    }
    Ok(())
}

async fn dispatch(state: Arc<AppState>, req: IpcRequest) -> IpcResponse {
    match req {
        IpcRequest::Status => IpcResponse::Status(state.status.read().await.clone()),
        IpcRequest::SetAuto => IpcResponse::Status(state.set_auto().await),
        IpcRequest::SetMode {
            mode,
            throttle_delay_us,
            reason,
            ttl_sec,
        } => IpcResponse::Status(state.set_manual(mode, throttle_delay_us, reason, ttl_sec).await),
        IpcRequest::ProbePeers => {
            let peers = state.config.read().await.peers.clone();
            IpcResponse::Peers(probe_all_peers(peers).await)
        }
        IpcRequest::ListJobs => {
            let mut jobs: Vec<JobRecord> = state
                .jobs
                .read()
                .await
                .values()
                .map(|j| j.record.clone())
                .collect();
            jobs.sort_by(|a, b| b.started_at_unix.cmp(&a.started_at_unix));
            IpcResponse::Jobs(jobs)
        }
        IpcRequest::RunJob {
            target_node,
            request,
        } => {
            let cfg = state.config.read().await.clone();
            match target_node.as_deref() {
                None | Some("local") => match start_local_job(Arc::clone(&state), request).await {
                    Ok(job) => IpcResponse::Job(job),
                    Err(e) => IpcResponse::Error { error: e.to_string() },
                },
                Some("auto") => match select_best_peer(&state, request.gpu).await {
                    Ok(Some(peer)) => match run_job_on_peer(peer, request).await {
                        Ok(job) => IpcResponse::Job(job),
                        Err(e) => IpcResponse::Error { error: e.to_string() },
                    },
                    Ok(None) => match start_local_job(Arc::clone(&state), request).await {
                        Ok(job) => IpcResponse::Job(job),
                        Err(e) => IpcResponse::Error { error: e.to_string() },
                    },
                    Err(e) => IpcResponse::Error { error: e.to_string() },
                },
                Some(name) if name == cfg.node_name => {
                    match start_local_job(Arc::clone(&state), request).await {
                        Ok(job) => IpcResponse::Job(job),
                        Err(e) => IpcResponse::Error { error: e.to_string() },
                    }
                }
                Some(name) => match cfg.peers.iter().find(|p| p.name == name).cloned() {
                    Some(peer) => match run_job_on_peer(peer, request).await {
                        Ok(job) => IpcResponse::Job(job),
                        Err(e) => IpcResponse::Error { error: e.to_string() },
                    },
                    None => IpcResponse::Error {
                        error: format!("unknown node: {name}"),
                    },
                },
            }
        }
        IpcRequest::StopJob { job_id } => match stop_local_job(&state, &job_id).await {
            Ok(job) => IpcResponse::Job(job),
            Err(e) => IpcResponse::Error { error: e.to_string() },
        },
    }
}
