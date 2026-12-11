#!/bin/bash
# Collect a reproducible snapshot of the Linux HUD VM before any HUD check.
set -uo pipefail
OUT="${1:-$HOME/qa/evidence/probe}"
mkdir -p "$OUT"
{
  echo "collected_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "hostname=$(hostname)"
  echo "kernel=$(uname -r)"
  echo "arch=$(uname -m)"
  echo "boot_id=$(cat /proc/sys/kernel/random/boot_id)"
  echo "cmdline=$(cat /proc/cmdline)"
  echo "session_type=${XDG_SESSION_TYPE:-unset}"
  echo "desktop_session=${DESKTOP_SESSION:-unset}"
  echo "display=${DISPLAY:-unset}"
  echo "wayland_display=${WAYLAND_DISPLAY:-unset}"
} > "$OUT/session.txt"
cat /etc/os-release > "$OUT/os-release.txt"
lscpu > "$OUT/lscpu.txt" 2>&1
free -h > "$OUT/memory.txt" 2>&1
df -hT > "$OUT/disk.txt" 2>&1
ip -4 addr > "$OUT/ip-addr.txt" 2>&1
ip route > "$OUT/ip-route.txt" 2>&1
resolvectl status > "$OUT/dns.txt" 2>&1
ls -l /dev/dri > "$OUT/dri.txt" 2>&1
ls -l /dev/fb* > "$OUT/fb.txt" 2>&1
sudo dmesg > "$OUT/dmesg.txt" 2>&1
grep -Ei 'hyperv|hyper-v|drm|frame buffer|fb0|vmbus' "$OUT/dmesg.txt" > "$OUT/dmesg-hyperv.txt" 2>&1
dpkg-query -W -f='${Package}\t${Version}\n' \
  ubuntu-desktop-minimal gnome-shell mutter plasma-desktop plasma-workspace kwin-wayland \
  sway wlroots openbox xserver-xorg-core xserver-xorg-video-fbdev xdotool imagemagick \
  grim wtype ydotool tesseract-ocr cloud-init linux-image-generic 2>/dev/null \
  > "$OUT/packages.txt"
{
  echo "--- xrandr ---"
  DISPLAY=${DISPLAY:-:0} xrandr --query 2>&1 || true
  echo "--- xdpyinfo ---"
  DISPLAY=${DISPLAY:-:0} xdpyinfo 2>&1 | head -60 || true
  echo "--- xprop root ---"
  DISPLAY=${DISPLAY:-:0} xprop -root 2>&1 | head -80 || true
} > "$OUT/x11.txt"
echo "probe written to $OUT"
