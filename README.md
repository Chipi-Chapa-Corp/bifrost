# Bifrost

Zero-VPS home compute & **AMD/Vulkan GPU preemption mesh** for Linux, **Atomic Fedora (Silverblue / Kinoite / Bazzite)**, **Flatpaks**, and **Podman/Docker containers**.

Your desktop, games, and local T3 Code stay 100% private and always win instantaneously — idle peer hardware runs isolated low-priority CPU/GPU workloads in the background.

## How It Works

```
Your T3 Code (local) ──► bifrost CLI / MCP ──► Tailscale / WireGuard P2P
                                                      │
                   ┌──────────────────────────────────┼──────────────────────────────────┐
                   ▼                                  ▼                                  ▼
             Peer Node A                        Peer Node B                        Peer Node C
     ┌─────────────────────────┐
     │ Owner (CPUWeight=100,   │  Wayland / Steam / Flatpak games — instant priority
     │        dmem.low VRAM)   │
     ├─────────────────────────┤
     │ Guest (CPUWeight=10,    │  Podman / systemd-run + VK_LAYER_BIFROST_preempt
     │        dmem.max VRAM)   │  • vkCreateDevice  → VK_QUEUE_GLOBAL_PRIORITY_LOW_EXT (-512)
     └─────────────────────────┘  • vkQueueSubmit   → 1ns shm check → vkDeviceWaitIdle + futex
```

- **No `/usr` mutations:** installs user-locally (`~/.local/bin`, `~/.local/share/bifrost/layer`, `~/.local/share/vulkan/implicit_layer.d`) — works natively on immutable Atomic Fedora.
- **Zero-risk to your games:** the Vulkan layer is gated by `enable_environment: BIFROST_PREEMPT=1`, so owner apps never load it.
- **Zero-deadlock GPU pause:** unlike `SIGSTOP` (which hangs `amdgpu`/KFD eviction), `VK_LAYER_BIFROST_preempt` drains active command buffers via `vkDeviceWaitIdle` and parks on a shared-memory `futex`. On Linux 6.15+ (`amdgpu`), `dmem` cgroup TTM transparently evicts idle guest VRAM to GTT (system RAM) while your game takes 100% of the GPU.
- **Flatpak-aware in both directions:** detects owner Flatpak games (`app-flatpak-*` cgroup scopes) to auto-pause guests, and lets you wrap sandboxed Flatpak workloads under Bifrost preemption.

## Quickstart

### Build & Install (Atomic Fedora / Linux)

```bash
make all
make install
```

Optional integrations:

```bash
# Allow Flatpak workloads to read Bifrost's layer & SHM (user-local, RO)
bifrost install --flatpak

# Print the 3-line systemd drop-in to delegate Linux 6.15+ AMD VRAM `dmem` cgroups
bifrost install --dmem-dropin

# Start the daemon
systemctl --user daemon-reload
systemctl --user enable --now bifrostd

# Verify everything
bifrost doctor
```

## CLI

```bash
# Live local status, GPU clients, dmem & headroom
bifrost status
bifrost status --watch
bifrost status --json

# Instant GPU controls (sub-millisecond SHM + FUTEX_WAKE)
bifrost pause --reason "gaming" --for 2h
bifrost throttle --delay-ms 15
bifrost resume
bifrost auto

# Run any local command or Flatpak under Bifrost CPU + GPU preemption
bifrost wrap -- llama-cli -m model.gguf -p "hello"
bifrost wrap -- flatpak run org.blender.Blender -b scene.blend -f 1

# Container integration (Podman / Docker / Distrobox)
podman run --rm $(bifrost env podman) fedora:43 my-vulkan-job

# Route jobs across your Tailscale / WireGuard peer mesh
bifrost peers token
bifrost peers add andrey http://100.64.0.12:7420 <token>
bifrost peers
bifrost run --node auto --gpu --image ghcr.io/ggml-org/llama.cpp:full-vulkan -- llama-bench
bifrost jobs
bifrost jobs stop <job_id>
```

### GameMode Hook (Optional)

Add to `~/.config/gamemode.ini` for zero-latency pause whenever you launch a game via `gamemoderun`:

```ini
[custom]
start=bifrost pause --reason gamemode
end=bifrost auto
```

## MCP Server (T3 Code / Claude / Codex)

`bifrost mcp` exposes a standard stdio JSON-RPC 2.0 MCP server with 6 tools:

| Tool | Purpose |
| --- | --- |
| `bifrost_status` | Live CPU, RAM, GPU busy %, VRAM, `dmem`, owner/guest clients, headroom |
| `bifrost_set_mode` | Switch `auto` / `run` / `throttle` / `pause` with optional `delay_ms`, `ttl_sec`, `reason` |
| `bifrost_peers` | Parallel live probe of all configured mesh peers |
| `bifrost_run` | Run a workload locally, on `auto` best headroom peer, or on a named peer (native or Podman) |
| `bifrost_jobs` | List active/recent jobs or stop one by `stop_job_id` |
| `bifrost_env` | Emit ready-to-use env vars / flags for `shell`, `podman`, `docker`, `flatpak` |

Example MCP configuration:

```json
{
  "command": "bifrost",
  "args": ["mcp"]
}
```

## Architecture

- `layer/` — ~320-line zero-dependency C11 Vulkan implicit layer (`libVkLayer_bifrost_preempt.so`, links only `libc.so.6`).
- `crates/bifrost-core` — 64-byte C-ABI shared memory block, config, Linux `/proc` & DRM `fdinfo` telemetry, `dmem` cgroups, IPC/mesh protocol.
- `crates/bifrostd` — Automatic owner-activity governor, Unix socket IPC, Tailscale-ready HTTP/JSON peer API, Podman/systemd-run job runner.
- `crates/bifrost-cli` — `bifrost` CLI, Atomic-Fedora/Flatpak installer, `doctor`, and built-in `bifrost mcp` server.
- `crates/bifrost-vk-test` — End-to-end Vulkan compute stress harness to verify live `RUN` / `THROTTLE` / `PAUSE` / `RESUME` transitions on real AMD hardware.

## License

MIT
