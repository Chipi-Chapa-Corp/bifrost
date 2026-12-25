use crate::client::send_ipc;
use anyhow::Result;
use bifrost_core::env;
use bifrost_core::protocol::{IpcRequest, IpcResponse, RunJobRequest};
use bifrost_core::shm::GpuMode;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

pub fn serve_mcp_stdio(socket: Option<&Path>) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                write_rpc(
                    &mut stdout,
                    json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("parse error: {e}") }
                    }),
                )?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        if id.is_none() {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "bifrost",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_schemas() }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let call_res = handle_tool(socket, name, args);
                match call_res {
                    Ok(val) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val)? }],
                            "isError": false
                        }
                    }),
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": e.to_string() }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") }
            }),
        };

        write_rpc(&mut stdout, response)?;
    }

    Ok(())
}

fn write_rpc(stdout: &mut io::Stdout, val: Value) -> Result<()> {
    let encoded = serde_json::to_string(&val)?;
    stdout.write_all(encoded.as_bytes())?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

fn handle_tool(socket: Option<&Path>, name: &str, args: Value) -> Result<Value> {
    match name {
        "bifrost_status" => ipc_to_json(send_ipc(socket, &IpcRequest::Status)?),
        "bifrost_set_mode" => {
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("auto");
            let req = match mode {
                "auto" => IpcRequest::SetAuto,
                "run" => IpcRequest::SetMode {
                    mode: GpuMode::Run,
                    throttle_delay_us: None,
                    reason: args.get("reason").and_then(Value::as_str).map(String::from),
                    ttl_sec: args.get("ttl_sec").and_then(Value::as_u64),
                },
                "throttle" => IpcRequest::SetMode {
                    mode: GpuMode::Throttle,
                    throttle_delay_us: args
                        .get("delay_ms")
                        .and_then(Value::as_u64)
                        .map(|ms| (ms * 1000) as u32),
                    reason: args.get("reason").and_then(Value::as_str).map(String::from),
                    ttl_sec: args.get("ttl_sec").and_then(Value::as_u64),
                },
                "pause" => IpcRequest::SetMode {
                    mode: GpuMode::Pause,
                    throttle_delay_us: None,
                    reason: args.get("reason").and_then(Value::as_str).map(String::from),
                    ttl_sec: args.get("ttl_sec").and_then(Value::as_u64),
                },
                other => anyhow::bail!("invalid mode '{other}', expected auto|run|throttle|pause"),
            };
            ipc_to_json(send_ipc(socket, &req)?)
        }
        "bifrost_peers" => ipc_to_json(send_ipc(socket, &IpcRequest::ProbePeers)?),
        "bifrost_run" => {
            let command: Vec<String> = args
                .get("command")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            if command.is_empty() {
                anyhow::bail!("command array is required");
            }
            let target_node = args.get("node").and_then(Value::as_str).map(String::from);
            let req = RunJobRequest {
                command,
                image: args.get("image").and_then(Value::as_str).map(String::from),
                cwd: args.get("cwd").and_then(Value::as_str).map(String::from),
                gpu: args.get("gpu").and_then(Value::as_bool).unwrap_or(false),
                cpu_weight: args
                    .get("cpu_weight")
                    .and_then(Value::as_u64)
                    .map(|v| v as u32),
                memory_max_mb: args.get("memory_max_mb").and_then(Value::as_u64),
                env: Vec::new(),
            };
            ipc_to_json(send_ipc(
                socket,
                &IpcRequest::RunJob {
                    target_node,
                    request: req,
                },
            )?)
        }
        "bifrost_jobs" => {
            if let Some(stop_id) = args.get("stop_job_id").and_then(Value::as_str) {
                ipc_to_json(send_ipc(
                    socket,
                    &IpcRequest::StopJob {
                        job_id: stop_id.to_string(),
                    },
                )?)
            } else {
                ipc_to_json(send_ipc(socket, &IpcRequest::ListJobs)?)
            }
        }
        "bifrost_env" => {
            let format = args.get("format").and_then(Value::as_str).unwrap_or("shell");
            let gpu = args.get("gpu").and_then(Value::as_bool).unwrap_or(true);
            let out = match format {
                "podman" | "docker" => json!({ "format": format, "flags": env::container_flags(gpu) }),
                "flatpak" => json!({ "format": "flatpak", "flags": env::flatpak_flags() }),
                _ => json!({ "format": "shell", "env": env::shell_exports() }),
            };
            Ok(out)
        }
        "bifrost_share" => {
            let cfg = bifrost_core::config::Config::load_or_create(
                &bifrost_core::config::Config::default_path(),
            )?;
            let ts = bifrost_core::tailscale::inspect_tailscale();
            let (bound, bind_mode) = bifrost_core::tailscale::resolve_bind_addr(&cfg.listen_addr, 7420);
            Ok(json!({
                "share": cfg.share,
                "listen_addr": cfg.listen_addr,
                "resolved_bind": bound,
                "bind_mode": bind_mode,
                "tailscale": ts,
                "guest_count": cfg.guests.len(),
            }))
        }
        other => anyhow::bail!("unknown tool: {other}"),
    }
}

fn ipc_to_json(resp: IpcResponse) -> Result<Value> {
    match resp {
        IpcResponse::Error { error } => anyhow::bail!(error),
        other => Ok(serde_json::to_value(other)?),
    }
}

fn tool_schemas() -> Value {
    json!([
        {
            "name": "bifrost_status",
            "description": "Get live local Bifrost node telemetry: GPU preemption mode (run/throttle/pause), CPU/RAM/VRAM load, dmem cgroup status, owner vs guest GPU clients, and headroom score.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "bifrost_set_mode",
            "description": "Control GPU preemption mode immediately: auto (governor), run (full speed), throttle (soft duty-cycle), or pause (instant clean Vulkan drain + futex sleep).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["auto", "run", "throttle", "pause"] },
                    "delay_ms": { "type": "integer", "description": "Inter-submit delay in ms for throttle mode (default 12)." },
                    "ttl_sec": { "type": "integer", "description": "Auto-revert to auto governor after this many seconds." },
                    "reason": { "type": "string", "description": "Human-readable reason for the override." }
                },
                "required": ["mode"]
            }
        },
        {
            "name": "bifrost_peers",
            "description": "Probe all configured Bifrost mesh peer nodes over Tailscale/WireGuard/LAN and return reachability, latency, GPU mode, and headroom scores.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "bifrost_run",
            "description": "Run a compute or GPU workload locally or on the best available peer node ('auto' or peer name), optionally inside a Podman/Docker container with Bifrost Vulkan preemption attached.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "array", "items": { "type": "string" }, "description": "Command and arguments to execute." },
                    "node": { "type": "string", "description": "'auto' (best headroom peer), 'local', or a specific peer name." },
                    "gpu": { "type": "boolean", "description": "Attach AMD/Vulkan GPU devices and preemption layer." },
                    "image": { "type": "string", "description": "Optional Podman/Docker container image." },
                    "cwd": { "type": "string", "description": "Working directory to mount or execute in." },
                    "cpu_weight": { "type": "integer", "description": "systemd cgroup CPUWeight (default 10)." },
                    "memory_max_mb": { "type": "integer", "description": "Hard RAM limit in MiB." }
                },
                "required": ["command"]
            }
        },
        {
            "name": "bifrost_jobs",
            "description": "List running and recent Bifrost jobs, or stop a running job by setting stop_job_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "stop_job_id": { "type": "string", "description": "If set, sends SIGTERM to stop this job." }
                }
            }
        },
        {
            "name": "bifrost_env",
            "description": "Get exact environment variables or mount flags to inject Bifrost GPU preemption into shell, Podman, Docker, or Flatpak workloads.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["shell", "podman", "docker", "flatpak"] },
                    "gpu": { "type": "boolean" }
                }
            }
        },
        {
            "name": "bifrost_share",
            "description": "Inspect this host's configured sharing budget (CPUWeight, max CPUs, max RAM, max VRAM, max disk, max concurrent jobs, GPU toggle) and Tailscale bind status.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}
