use crate::runner::{start_local_job, stop_local_job};
use crate::state::AppState;
use anyhow::{Context, Result, bail};
use bifrost_core::config::PeerConfig;
use bifrost_core::protocol::{JobRecord, NodeStatus, PeerProbe, RunJobRequest};
use serde::Deserialize;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

pub async fn serve_mesh_http(state: Arc<AppState>, listen_addr: String) -> Result<()> {
    let listener = TcpListener::bind(&listen_addr)
        .await
        .with_context(|| format!("bind mesh listener on {listen_addr}"))?;
    info!(addr = %listen_addr, "mesh HTTP API listening");

    loop {
        let (stream, _) = listener.accept().await?;
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            if let Err(err) = handle_http(st, stream).await {
                warn!(error = %err, "mesh HTTP request error");
            }
        });
    }
}

async fn handle_http(state: Arc<AppState>, mut stream: TcpStream) -> Result<()> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let header_end;

    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = find_header_end(&raw) {
            header_end = pos;
            break;
        }
        if raw.len() > 64 * 1024 {
            write_json(&mut stream, 413, &serde_json::json!({"error": "headers too large"})).await?;
            return Ok(());
        }
    }

    let (method, path, content_len, auth_header) = {
        let header_str = std::str::from_utf8(&raw[..header_end])?;
        let mut lines = header_str.lines();
        let req_line = lines.next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();

        let mut content_len = 0usize;
        let mut auth_header = None;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse().unwrap_or(0);
                } else if k.eq_ignore_ascii_case("authorization") {
                    auth_header = Some(v.trim().to_string());
                }
            }
        }
        (method, path, content_len, auth_header)
    };

    let body_start = header_end + 4;
    if content_len > 2 * 1024 * 1024 {
        write_json(&mut stream, 413, &serde_json::json!({"error": "body too large"})).await?;
        return Ok(());
    }
    while raw.len() < body_start + content_len {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let body = &raw[body_start..(body_start + content_len).min(raw.len())];

    let expected_token = state.config.read().await.auth_token.clone();
    let provided = auth_header
        .as_deref()
        .and_then(|v| v.strip_prefix("Bearer "));
    if provided != Some(expected_token.as_str()) {
        write_json(&mut stream, 401, &serde_json::json!({"error": "unauthorized"})).await?;
        return Ok(());
    }

    match (method.as_str(), path.as_str()) {
        ("GET", "/v1/status") => {
            let status = state.status.read().await.clone();
            write_json(&mut stream, 200, &status).await?;
        }
        ("GET", "/v1/jobs") => {
            let jobs: Vec<JobRecord> = state
                .jobs
                .read()
                .await
                .values()
                .map(|j| j.record.clone())
                .collect();
            write_json(&mut stream, 200, &jobs).await?;
        }
        ("POST", "/v1/jobs/run") => match serde_json::from_slice::<RunJobRequest>(body) {
            Ok(req) => match start_local_job(Arc::clone(&state), req).await {
                Ok(job) => write_json(&mut stream, 200, &job).await?,
                Err(e) => {
                    write_json(&mut stream, 400, &serde_json::json!({"error": e.to_string()})).await?
                }
            },
            Err(e) => {
                write_json(&mut stream, 400, &serde_json::json!({"error": e.to_string()})).await?
            }
        },
        ("POST", "/v1/jobs/stop") => {
            #[derive(Deserialize)]
            struct StopPayload {
                job_id: String,
            }
            match serde_json::from_slice::<StopPayload>(body) {
                Ok(p) => match stop_local_job(&state, &p.job_id).await {
                    Ok(job) => write_json(&mut stream, 200, &job).await?,
                    Err(e) => {
                        write_json(&mut stream, 404, &serde_json::json!({"error": e.to_string()}))
                            .await?
                    }
                },
                Err(e) => {
                    write_json(&mut stream, 400, &serde_json::json!({"error": e.to_string()})).await?
                }
            }
        }
        _ => {
            write_json(&mut stream, 404, &serde_json::json!({"error": "not found"})).await?;
        }
    }

    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_json<T: serde::Serialize>(
    stream: &mut TcpStream,
    code: u16,
    payload: &T,
) -> Result<()> {
    let body = serde_json::to_vec(payload)?;
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    Ok(())
}

pub async fn probe_all_peers(peers: Vec<PeerConfig>) -> Vec<PeerProbe> {
    let mut handles = Vec::with_capacity(peers.len());
    for peer in peers {
        handles.push(tokio::task::spawn_blocking(move || probe_one_peer(&peer)));
    }
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(res) = h.await {
            out.push(res);
        }
    }
    out
}

fn probe_one_peer(peer: &PeerConfig) -> PeerProbe {
    let url = format!("{}/v1/status", peer.url.trim_end_matches('/'));
    let started = Instant::now();
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .new_agent();

    match agent
        .get(&url)
        .header("Authorization", &format!("Bearer {}", peer.token))
        .call()
    {
        Ok(mut resp) => match resp.body_mut().read_json::<NodeStatus>() {
            Ok(status) => PeerProbe {
                name: peer.name.clone(),
                url: peer.url.clone(),
                tags: peer.tags.clone(),
                reachable: true,
                latency_ms: Some(started.elapsed().as_millis() as u64),
                status: Some(status),
                error: None,
            },
            Err(e) => PeerProbe {
                name: peer.name.clone(),
                url: peer.url.clone(),
                tags: peer.tags.clone(),
                reachable: false,
                latency_ms: Some(started.elapsed().as_millis() as u64),
                status: None,
                error: Some(e.to_string()),
            },
        },
        Err(e) => PeerProbe {
            name: peer.name.clone(),
            url: peer.url.clone(),
            tags: peer.tags.clone(),
            reachable: false,
            latency_ms: None,
            status: None,
            error: Some(e.to_string()),
        },
    }
}

pub async fn run_job_on_peer(peer: PeerConfig, req: RunJobRequest) -> Result<JobRecord> {
    tokio::task::spawn_blocking(move || {
        let url = format!("{}/v1/jobs/run", peer.url.trim_end_matches('/'));
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .new_agent();
        let mut resp = agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", peer.token))
            .send_json(&req)
            .map_err(|e| anyhow::anyhow!("peer {} error: {e}", peer.name))?;
        let job: JobRecord = resp.body_mut().read_json()?;
        Ok(job)
    })
    .await
    .map_err(|e| anyhow::anyhow!("join error: {e}"))?
}

pub async fn select_best_peer(
    state: &AppState,
    require_gpu: bool,
) -> Result<Option<PeerConfig>> {
    let cfg = state.config.read().await.clone();
    let local = state.status.read().await.clone();
    let local_ok = !require_gpu || !local.gpus.is_empty();
    let mut best_score = if local_ok { local.headroom_score } else { -1.0 };
    let mut best_peer: Option<PeerConfig> = None;

    let probes = probe_all_peers(cfg.peers.clone()).await;
    for probe in probes {
        if !probe.reachable {
            continue;
        }
        let Some(st) = probe.status else {
            continue;
        };
        if require_gpu && st.gpus.is_empty() {
            continue;
        }
        if st.headroom_score > best_score {
            best_score = st.headroom_score;
            best_peer = cfg.peers.iter().find(|p| p.name == probe.name).cloned();
        }
    }

    if best_score < 0.0 {
        bail!("no node available satisfying requirements");
    }
    Ok(best_peer)
}
