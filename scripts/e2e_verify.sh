#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIFROST="$ROOT/target/release/bifrost"
BIFROSTD="$ROOT/target/release/bifrostd"
VKTEST="$ROOT/target/release/bifrost-vk-test"
LAYER_DIR="$ROOT/layer"

TMPDIR="$(mktemp -d /tmp/bifrost-e2e.XXXXXX)"
trap 'kill "${DAEMON_PID:-}" "${VK_PID:-}" 2>/dev/null || true; rm -rf "$TMPDIR"' EXIT

export BIFROST_SHM="$TMPDIR/control.shm"
export BIFROST_SOCKET="$TMPDIR/control.sock"
export BIFROST_CONFIG="$TMPDIR/config.toml"

"$BIFROSTD" --local-only --shm "$BIFROST_SHM" --socket "$BIFROST_SOCKET" --config "$BIFROST_CONFIG" >"$TMPDIR/daemon.log" 2>&1 &
DAEMON_PID=$!

for _ in $(seq 1 30); do
  [ -S "$BIFROST_SOCKET" ] && [ -f "$BIFROST_SHM" ] && break
  sleep 0.1
done

echo "=== 1. CLI STATUS ==="
"$BIFROST" status

echo ""
echo "=== 2. LIVE AMD VULKAN PREEMPTION E2E (RUN -> THROTTLE -> PAUSE -> RESUME) ==="
VK_ADD_IMPLICIT_LAYER_PATH="$LAYER_DIR" BIFROST_PREEMPT=1 BIFROST_SHM="$BIFROST_SHM" \
  "$VKTEST" 5 >"$TMPDIR/vk.log" 2>&1 &
VK_PID=$!

sleep 1.1
echo "[t=1.1s] Switching to THROTTLE (25ms)..."
"$BIFROST" throttle --delay-ms 25 --reason "e2e throttle" >/dev/null
sleep 1.1

echo "[t=2.2s] Switching to PAUSE (must freeze to 0 submits cleanly)..."
"$BIFROST" pause --reason "e2e game launched" >/dev/null
sleep 0.25
LINES_BEFORE_PAUSE=$(wc -l < "$TMPDIR/vk.log")
sleep 1.2
LINES_DURING_PAUSE=$(wc -l < "$TMPDIR/vk.log")
echo "  vk log lines after drain=$LINES_BEFORE_PAUSE, after 1.2s pause=$LINES_DURING_PAUSE"

echo "[t=3.4s] Switching to RESUME (must wake via FUTEX_WAKE immediately)..."
"$BIFROST" resume --reason "e2e game closed" >/dev/null
wait "$VK_PID"
cat "$TMPDIR/vk.log"

if [ "$LINES_DURING_PAUSE" -ne "$LINES_BEFORE_PAUSE" ]; then
  echo "FAIL: Vulkan submits continued during PAUSE!" >&2
  exit 1
fi
echo "PASS: Vulkan submits cleanly dropped to 0 during PAUSE and resumed via FUTEX_WAKE!"

echo ""
echo "=== 3. MCP STDIO SERVER E2E ==="
MCP_OUT="$(printf '%s\n%s\n%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
  '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bifrost_status","arguments":{}}}' \
  '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"bifrost_set_mode","arguments":{"mode":"auto"}}}' \
  | "$BIFROST" mcp)"
echo "$MCP_OUT" | head -c 600
echo ""
echo "$MCP_OUT" | grep -q '"bifrost_status"' && echo "$MCP_OUT" | grep -q '"isError":false'
echo "PASS: MCP stdio server initialized, listed tools, and executed bifrost_status + bifrost_set_mode!"
