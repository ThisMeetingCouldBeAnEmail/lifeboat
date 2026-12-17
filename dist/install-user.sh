#!/bin/bash
# Lifeboat 5, per-user install (no root needed):
#  - copies the binary to ~/.local/bin/lifeboat
#  - points your Lifeboat / BackupMgr launchers in ~/.local/share/applications at it,
#    keeping their Icon= lines (e.g. the rounded WhiteSur icon)
# Scheduled backups: the app turns the per-user timer on with your first scheduled job
# (or run: lifeboat scheduler).
# A binary of another version that was there before stays next to it as lifeboat.previous.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=target/release/lifeboat
[ -x "$BIN" ] || cargo build --release
OLD="$HOME/.local/bin/lifeboat"
if [ -x "$OLD" ] && [ "$("$OLD" --version)" != "$("$BIN" --version)" ]; then cp -p "$OLD" "$OLD.previous"; fi
install -Dm755 "$BIN" "$OLD"
APPS="$HOME/.local/share/applications"
mkdir -p "$APPS"
for name in backupmgr-app backupmgr; do
  f="$APPS/$name.desktop"
  icon=$( [ -f "$f" ] && sed -n 's/^Icon=//p' "$f" | head -1 || true)
  [ -n "$icon" ] || icon=$( [ "$name" = backupmgr-app ] && echo rounded-backupmgr-app || echo rounded-backupmgr)
  # only once: a later install must not replace the Lifeboat 3 launcher with a newer one
  if [ -f "$f" ] && [ ! -f "$f.lifeboat3.bak" ]; then cp "$f" "$f.lifeboat3.bak"; fi
  sed -e "s|@EXEC@|$HOME/.local/bin/lifeboat|" -e "s|@ICON@|$icon|" "dist/$name.desktop.in" > "$f"
done
update-desktop-database "$APPS" 2>/dev/null || true
kbuildsycoca6 >/dev/null 2>&1 || true
echo "Lifeboat 5 installed to ~/.local/bin/lifeboat; launchers updated (old ones saved as *.lifeboat3.bak)."
