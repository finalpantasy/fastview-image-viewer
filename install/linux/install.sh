#!/bin/sh
# Per-user install and default-app registration. Usage: install.sh [path-to-fastview]
set -e
here="$(dirname "$0")"
bin="${1:-$here/fastview}"
[ -f "$bin" ] || bin="$here/../../target/release/fastview"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
install -m 755 "$bin" "$HOME/.local/bin/fastview"
sed "s|^Exec=fastview|Exec=$HOME/.local/bin/fastview|" "$(dirname "$0")/fastview.desktop" > "$HOME/.local/share/applications/fastview.desktop"
update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
for t in image/jpeg image/png image/gif image/webp image/bmp; do
  xdg-mime default fastview.desktop "$t"
done
echo "Installed. Check: xdg-mime query default image/png"
