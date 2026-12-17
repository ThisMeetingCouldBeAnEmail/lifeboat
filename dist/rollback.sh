#!/bin/bash
# Goes back to Lifeboat 3 (run with sudo). Imported jobs kept writing the Lifeboat 3
# format, so restore points made by Lifeboat 4 stay readable by the old version.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "run with sudo"; exit 1; }
systemctl disable --now lifeboat-system.timer 2>/dev/null || true
for name in backupmgr-app backupmgr; do
  [ -f "/var/lib/lifeboat/$name.desktop.lifeboat3" ] && cp "/var/lib/lifeboat/$name.desktop.lifeboat3" "/usr/share/applications/$name.desktop"
done
U=${SUDO_USER:-}
if [ -n "$U" ]; then
  H=$(getent passwd "$U" | cut -d: -f6)
  a="$H/.config/autostart/backupmgr-tray.desktop"
  [ -f "$a.lifeboat3" ] && mv "$a.lifeboat3" "$a"
  for name in backupmgr-app backupmgr; do
    f="$H/.local/share/applications/$name.desktop"
    [ -f "$f.lifeboat3.bak" ] && cp "$f.lifeboat3.bak" "$f" && chown "$U:" "$f"
  done
fi
systemctl enable --now backupmgr.service
echo "Back on Lifeboat 3. Lifeboat 4 files remain in /usr/local/bin/lifeboat, /etc/lifeboat and /var/lib/lifeboat."
