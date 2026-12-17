#!/bin/bash
# Lifeboat 5, system install (run with sudo). Replaces the Lifeboat 3 service:
#  - installs /usr/local/bin/lifeboat (root-owned; the polkit policy names this path)
#  - installs the polkit action and the lifeboat-system timer for administrator jobs
#  - points the system launchers at Lifeboat 5 (icons kept)
#  - stops and disables backupmgr.service (the old daemon and its web/socket API) and the
#    old tray autostart; the old binaries and /var/lib/backupmgr stay for rollback.sh
# Import the old jobs afterwards in the app: Settings > Lifeboat 3 > Import.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "run with sudo"; exit 1; }
cd "$(dirname "$0")/.."
BIN=target/release/lifeboat
[ -x "$BIN" ] || { echo "build first: cargo build --release"; exit 1; }
if [ -f /var/lib/backupmgr/state.json ] && grep -q '"lastStatus":"Running"' /var/lib/backupmgr/state.json 2>/dev/null; then
  echo "A Lifeboat 3 backup is running; try again when it has finished."; exit 1
fi
# a binary of another version that was there before stays next to it as lifeboat.previous
OLD=/usr/local/bin/lifeboat
if [ -x "$OLD" ] && [ "$("$OLD" --version)" != "$("$BIN" --version)" ]; then cp -p "$OLD" "$OLD.previous"; fi
install -Dm755 -o root -g root "$BIN" /usr/local/bin/lifeboat
install -Dm644 dist/org.lifeboat.policy /usr/share/polkit-1/actions/org.lifeboat.policy
install -Dm644 dist/lifeboat-system.service /etc/systemd/system/lifeboat-system.service
install -Dm644 dist/lifeboat-system.timer /etc/systemd/system/lifeboat-system.timer
install -d -m755 /etc/lifeboat /var/lib/lifeboat
for name in backupmgr-app backupmgr; do
  f=/usr/share/applications/$name.desktop
  icon=$( [ -f "$f" ] && sed -n 's/^Icon=//p' "$f" | head -1 || echo drive-harddisk)
  # only once: a later install must not replace the Lifeboat 3 launcher with a newer one
  if [ -f "$f" ] && [ ! -f "/var/lib/lifeboat/$name.desktop.lifeboat3" ]; then cp "$f" "/var/lib/lifeboat/$name.desktop.lifeboat3"; fi
  sed -e "s|@EXEC@|/usr/local/bin/lifeboat|" -e "s|@ICON@|$icon|" "dist/$name.desktop.in" > "$f"
done
if systemctl is-enabled --quiet backupmgr.service 2>/dev/null || systemctl is-active --quiet backupmgr.service 2>/dev/null; then
  systemctl disable --now backupmgr.service
  echo "Stopped backupmgr.service (Lifeboat 3)."
fi
U=${SUDO_USER:-}
if [ -n "$U" ]; then
  H=$(getent passwd "$U" | cut -d: -f6)
  a="$H/.config/autostart/backupmgr-tray.desktop"
  [ -f "$a" ] && mv "$a" "$a.lifeboat3" && echo "Disabled the Lifeboat 3 tray autostart."
  # user launcher copies (rounded icons) point at the user binary or this one
  for name in backupmgr-app backupmgr; do
    f="$H/.local/share/applications/$name.desktop"
    [ -f "$f" ] && sed -i "s|^Exec=/usr/local/bin/backupmgr-app.*|Exec=/usr/local/bin/lifeboat %u|; s|^Exec=xdg-open http://localhost:8080|Exec=/usr/local/bin/lifeboat|" "$f"
  done
fi
systemctl daemon-reload
systemctl enable --now lifeboat-system.timer
update-desktop-database /usr/share/applications 2>/dev/null || true
echo "Lifeboat 5 installed. Jobs of Lifeboat 3 can be brought over in Settings > Lifeboat 3 > Import."
