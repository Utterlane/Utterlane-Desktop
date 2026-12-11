#!/bin/bash
# Launch the native X11 HUD and capture its window/root state plus a screenshot.
set -uo pipefail
BIN="${1:-$HOME/bin-utterlane-26fd7ca}"
OUT="${2:-$HOME/qa/evidence/x11}"
DATA="$HOME/qa/workspace"
export DISPLAY="${DISPLAY:-:0}"
export XAUTHORITY="${XAUTHORITY:-$HOME/.Xauthority}"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export XDG_SESSION_TYPE=x11
mkdir -p "$OUT" "$DATA"

# The HUD needs a compositor for its transparent background on X11.
if command -v picom >/dev/null 2>&1; then
  pgrep -x picom >/dev/null 2>&1 || picom --backend xrender --daemon
fi

{
  echo "launch_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "binary=$BIN"
  sha256sum "$BIN" 2>/dev/null || true
  echo "display=$DISPLAY"
  echo "xauthority=$XAUTHORITY"
  xrandr --query 2>&1 || true
} > "$OUT/launch.txt"

# The kept binary's comm name truncates, so match the anchored command line as
# well as the short target/debug/utterlane process name.
pkill -f '^/home/hud/bin-utterlane' 2>/dev/null || true
pkill -x utterlane 2>/dev/null || true
sleep 0.5
# The X11 adapter refuses a display inherited from SSH on purpose. This display
# is the VM's local :0, so remove only the SSH launch markers for the native run.
setsid env -u SSH_CONNECTION -u SSH_CLIENT -u SSH_TTY \
  "$BIN" --data-dir "$DATA" --no-tray --no-shortcuts \
  > "$OUT/app.log" 2>&1 < /dev/null &
APP_PID=$!
echo "$APP_PID" > "$OUT/app.pid"
echo "app_pid=$APP_PID" >> "$OUT/launch.txt"

for _ in $(seq 1 120); do
  if xdotool search --name 'Utterlane' >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done
sleep 2

xdotool search --name 'Utterlane' > "$OUT/windows.txt" 2>&1 || true
xwininfo -root -tree > "$OUT/root-tree.txt" 2>&1 || true
xprop -root > "$OUT/root-props.txt" 2>&1 || true
import -window root "$OUT/root.png" 2> "$OUT/import-root.log" || true

HUD="$(xdotool search --name 'Floating controls' 2>/dev/null | head -n1 || true)"
if [ -z "$HUD" ]; then
  HUD="$(xdotool search --name 'Utterlane' 2>/dev/null | tail -n1 || true)"
fi
echo "hud_window=$HUD" >> "$OUT/launch.txt"
if [ -n "$HUD" ]; then
  xprop -id "$HUD" > "$OUT/hud-props.txt" 2>&1 || true
  xwininfo -id "$HUD" > "$OUT/hud-xwininfo.txt" 2>&1 || true
  import -window "$HUD" "$OUT/hud.png" 2> "$OUT/import-hud.log" || true
  xdotool getwindowgeometry --shell "$HUD" > "$OUT/hud-geometry.txt" 2>&1 || true
fi

{
  echo "--- windows ---"
  cat "$OUT/windows.txt"
  echo "--- app log tail ---"
  tail -80 "$OUT/app.log"
  echo "--- process ---"
  ps -o pid,stat,etime,rss,cmd -p "$APP_PID" 2>&1 || true
} > "$OUT/summary.txt"
echo "hud-smoke complete: $OUT"
