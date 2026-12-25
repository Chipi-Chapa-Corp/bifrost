use crate::runner::{start_sandboxed_guest_job, stop_job};
use crate::state::AppState;
use anyhow::{Context, Result, bail};
use bifrost_core::config::{GuestPolicy, PeerConfig, constant_time_eq};
use bifrost_core::env;
use bifrost_core::protocol::{JobRecord, NodeStatus, PeerProbe, RunJobRequest};
use bifrost_core::tailscale::resolve_bind_addr;
use serde::Deserialize;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

const MAX_SYNC_BYTES: usize = 64 * 1024 * 1024;

pub async fn serve_mesh_http(state: Arc<AppState>, listen_addr: String) -> Result<()> {
    let (resolved, mode) = resolve_bind_addr(&listen_addr, 7420);
    if mode == "all-interfaces" {
        warn!(addr = %resolved, "listening on all interfaces (0.0.0.0); prefer `tailscale:7420`");
    } else if mode == "loopback-fallback" {
        warn!(
            configured = %listen_addr,
            bound = %resolved,
            "tailscale IPv4 not detected, bound safely to loopback only"
        );
    }
    let listener = TcpListener::bind(&resolved)
        .await
        .with_context(|| format!("bind mesh listener on {resolved}"))?;
    info!(addr = %resolved, mode, "mesh HTTP API listening (per-guest sandboxed)");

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
    let mut buf = [0u8; 8192];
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

    let max_body = if path == "/v1/sandbox/sync" {
        MAX_SYNC_BYTES
    } else {
        2 * 1024 * 1024
    };
    if content_len > max_body {
        write_json(&mut stream, 413, &serde_json::json!({"error": "body too large"})).await?;
        return Ok(());
    }

    let body_start = header_end + 4;
    while raw.len() < body_start + content_len {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let body = &raw[body_start..(body_start + content_len).min(raw.len())];

    let provided = auth_header
        .as_deref()
        .and_then(|v| v.strip_prefix("Bearer "));
    let guest: Option<GuestPolicy> = {
        let cfg = state.config.read().await;
        provided.and_then(|tok| {
            cfg.guests
                .iter()
                .find(|g| constant_time_eq(g.token.as_bytes(), tok.as_bytes()))
                .cloned()
        })
    };
    let Some(guest) = guest else {
        tokio::time::sleep(Duration::from_millis(250)).await;
        write_json(&mut stream, 401, &serde_json::json!({"error": "unauthorized guest token"})).await?;
        return Ok(());
    };

    match (method.as_str(), path.as_str()) {
        ("GET", "/v1/status") => {
            let mut status = state.status.read().await.clone();
            status.gpu_clients.clear();
            if status.reason.starts_with("owner ") {
                status.reason = "owner active".into();
            }
            write_json(&mut stream, 200, &status).await?;
        }
        ("GET", "/v1/jobs") => {
            let jobs: Vec<JobRecord> = state
                .jobs
                .read()
                .await
                .values()
                .filter(|j| j.record.owner == guest.name)
                .map(|j| j.record.clone())
                .collect();
            write_json(&mut stream, 200, &jobs).await?;
        }
        ("POST", "/v1/sandbox/sync") => {
            let guest_name = guest.name.clone();
            let host_disk_cap = state.config.read().await.share.max_disk_mb;
            let max_disk_bytes = guest.max_disk_mb.min(host_disk_cap) * 1024 * 1024;
            let payload = body.to_vec();
            let res = tokio::task::spawn_blocking(move || {
                extract_sandbox_tar(&guest_name, &payload, max_disk_bytes)
            })
            .await
            .map_err(|e| anyhow::anyhow!("join error: {e}"))?;
            match res {
                Ok(bytes) => {
                    write_json(
                        &mut stream,
                        200,
                        &serde_json::json!({"synced_bytes": bytes, "guest": guest.name}),
                    )
                    .await?
                }
                Err(e) => {
                    write_json(&mut stream, 400, &serde_json::json!({"error": e.to_string()})).await?
                }
            }
        }
        ("POST", "/v1/jobs/run") => match serde_json::from_slice::<RunJobRequest>(body) {
            Ok(req) => match start_sandboxed_guest_job(Arc::clone(&state), &guest, req).await {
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
                Ok(p) => match stop_job(&state, &p.job_id, Some(&guest.name)).await {
                    Ok(job) => write_json(&mut stream, 200, &job).await?,
                    Err(e) => {
                        write_json(&mut stream, 403, &serde_json::json!({"error": e.to_string()}))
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

fn extract_sandbox_tar(guest_name: &str, tar_gz: &[u8], max_disk_bytes: u64) -> Result<usize> {
    let dir = env::guest_sandbox_dir(guest_name);
    fs::create_dir_all(&dir)?;

    let mut list_child = Command::new("tar")
        .arg("-tvz")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn tar -tvz")?;
    if let Some(mut stdin) = list_child.stdin.take() {
        stdin.write_all(tar_gz)?;
    }
    let list_out = list_child.wait_with_output()?;
    if !list_out.status.success() {
        bail!(
            "invalid tar.gz archive: {}",
            String::from_utf8_lossy(&list_out.stderr)
        );
    }

    let mut archive_unpacked_bytes = 0u64;
    for line in String::from_utf8_lossy(&list_out.stdout).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let kind = trimmed.as_bytes()[0] as char;
        if kind != '-' && kind != 'd' {
            bail!("disallowed entry type '{kind}' in sandbox archive (no symlinks/hardlinks/devices)");
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 6 {
            continue;
        }
        let size: u64 = parts[2].parse().unwrap_or(0);
        archive_unpacked_bytes = archive_unpacked_bytes.saturating_add(size);
        let path = parts[5..].join(" ");
        if path.starts_with('/') || path.split('/').any(|seg| seg == "..") {
            bail!("unsafe path in archive: {path}");
        }
    }

    let existing_bytes = dir_size_bytes(&dir);
    if existing_bytes.saturating_add(archive_unpacked_bytes) > max_disk_bytes {
        bail!(
            "sandbox disk quota exceeded ({} + {} > {} MiB)",
            existing_bytes / (1024 * 1024),
            archive_unpacked_bytes / (1024 * 1024),
            max_disk_bytes / (1024 * 1024)
        );
    }

    let mut ext_child = Command::new("tar")
        .args(["-xz", "--no-same-owner", "--no-same-permissions", "-C"])
        .arg(&dir)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn tar -xz")?;
    if let Some(mut stdin) = ext_child.stdin.take() {
        stdin.write_all(tar_gz)?;
    }
    let ext_out = ext_child.wait_with_output()?;
    if !ext_out.status.success() {
        bail!(
            "extract failed: {}",
            String::from_utf8_lossy(&ext_out.stderr)
        );
    }
    Ok(tar_gz.len())
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(dir_size_bytes(&entry.path()));
        }
    }
    total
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
        403 => "Forbidden",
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
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent();

        if let Some(local_dir) = &req.cwd {
            let tar_out = Command::new("tar")
                .args(["-cz", "--exclude=.git", "--exclude=target", "--exclude=node_modules", "-C", local_dir, "."])
                .output()
                .with_context(|| format!("pack workspace {local_dir}"))?;
            if !tar_out.status.success() {
                bail!("failed to pack {local_dir}: {}", String::from_utf8_lossy(&tar_out.stderr));
            }
            let sync_url = format!("{}/v1/sandbox/sync", peer.url.trim_end_matches('/'));
            agent
                .post(&sync_url)
                .header("Authorization", &format!("Bearer {}", peer.token))
                .header("Content-Type", "application/gzip")
                .send(&tar_out.stdout[..])
                .map_err(|e| anyhow::anyhow!("sandbox sync to {} failed: {e}", peer.name))?;
        }

        let url = format!("{}/v1/jobs/run", peer.url.trim_end_matches('/'));
        let mut remote_req = req;
        remote_req.cwd = None;
        let mut resp = agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", peer.token))
            .send_json(&remote_req)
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
