#!/usr/bin/env bash
# Measures release binary size, cold startup -> first frame (ms), and idle RSS (MB)
# for `rudmes` on macOS Apple Silicon (Phase 0 gate: <200ms boot, <35MB RSS).

set -euo pipefail

BIN="${1:-target/release/rudmes}"
WAIT_MS="${2:-3000}"

if [[ ! -x "$BIN" ]]; then
    echo "Binary not found at $BIN — build with: cargo build --release" >&2
    exit 1
fi

SIZE_BYTES=$(stat -f%z "$BIN" 2>/dev/null || stat -c%s "$BIN")
SIZE_MB=$(awk "BEGIN { printf \"%.2f\", $SIZE_BYTES / (1024 * 1024) }")

LOG_FILE=$(mktemp -t rudmes-measure.XXXXXX)
trap 'rm -f "$LOG_FILE"' EXIT

START_NS=$(python3 -c 'import time; print(time.time_ns())')
"$BIN" --smoke-exit-after-ms "$WAIT_MS" >"$LOG_FILE" 2>&1 &
PID=$!

# Sample external RSS once the process has settled (after ~1.5s idle).
sleep 1.5
if kill -0 "$PID" 2>/dev/null; then
    PS_RSS_KB=$(ps -o rss= -p "$PID" | tr -d ' ')
    PS_RSS_MB=$(awk "BEGIN { printf \"%.2f\", $PS_RSS_KB / 1024 }")
else
    PS_RSS_MB="exited-early"
fi

wait "$PID" || true
END_NS=$(python3 -c 'import time; print(time.time_ns())')
TOTAL_MS=$(awk "BEGIN { printf \"%.1f\", ($END_NS - $START_NS) / 1000000 }")

echo "=== rudmes Phase 0 Measurement ==="
echo "Binary path       : $BIN"
echo "Binary size       : ${SIZE_MB} MB (gate: < 45 MB)"
echo "External idle RSS : ${PS_RSS_MB} MB (gate: < 35 MB Phase 0 / < 45 MB final)"
echo "Total smoke run   : ${TOTAL_MS} ms (wait=${WAIT_MS} ms)"

LATEST_LOG=$(ls -t "$HOME/.local/share/rudmes/logs/"rudmes.log* 2>/dev/null | head -n 1 || true)
if [[ -n "$LATEST_LOG" ]]; then
    echo "--- Latest telemetry lines ($LATEST_LOG) ---"
    grep -E "first frame rendered|smoke exit telemetry" "$LATEST_LOG" | tail -n 4 || true
fi
