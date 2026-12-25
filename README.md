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

- **Zero-trust per-teammate sandboxes:** remote peers authenticate with per-guest tokens (`bifrost guests add <name>`), NEVER run bare host commands, NEVER see your `$HOME`/SSH keys/T3 threads/running apps (`gpu_clients` redacted on remote `/v1/status`), and ALWAYS run inside hardened rootless Podman containers (`--cap-drop=ALL`, `--security-opt=no-new-privileges`, `--pids-limit`, `--memory`, `--network=none` by default, isolated `/workspace` volume, read-only 64-byte SHM without `control.sock`).
- **True 91% / 9% CPU priority:** `bifrost.slice` (`CPUWeight=10`) sits as a direct sibling of `app.slice` (`CPUWeight=100`) under `user@$UID.service`, and Podman containers are placed directly inside `--cgroup-parent=bifrost.slice`.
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

# Configure exactly how much of THIS machine you share with guests
bifrost share show
bifrost share set --cpu-weight 10 --max-cpus 8 --max-ram 16G --max-vram 10G --owner-vram-reserve 6G --max-disk 20G --max-jobs 2 --gpu true

# Hardened Tailscale setup (binds ONLY to 100.x.y.z:7420, never 0.0.0.0; prints least-privilege ACL)
bifrost tailscale setup
bifrost tailscale status
bifrost tailscale acl

# Allow a teammate on THIS machine with their own isolated sandbox, image allowlist & token
bifrost guests add andrey --gpu --memory-max-mb 16384 --max-disk-mb 20480 \
  --image ghcr.io/ggml-org/llama.cpp:full-vulkan \
  --allow-image 'ghcr.io/ggml-org/*' --allow-image 'docker.io/library/rust:*'
bifrost guests
bifrost guests rotate andrey

# Connect from your teammate's machine and route jobs across the Tailscale mesh
bifrost peers add artem http://100.64.0.10:7420 <guest_token>
bifrost peers
bifrost run --node auto --gpu --cwd . --image docker.io/library/rust:latest -- cargo test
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
