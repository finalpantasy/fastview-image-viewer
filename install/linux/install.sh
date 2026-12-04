#!/bin/sh
# Per-user install and default-app registration. Usage: install.sh [path-to-fastview]
set -e
here="$(dirname "$0")"
bin="${1:-$here/fastview}"
[ -f "$bin" ] || bin="$here/../../target/release/fastview"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
install -m 755 "$bin" "$HOME/.local/bin/fastview"
# AVIF, JPEG XL and animated PNG decoders, loaded only when such a file is opened.
codecs="$(dirname "$bin")/libfastview_codecs.so"
if [ -f "$codecs" ]; then
  mkdir -p "$HOME/.local/lib/fastview"
  install -m 644 "$codecs" "$HOME/.local/lib/fastview/"
else
  echo "Warning: libfastview_codecs.so not found: AVIF, JPEG XL and animated PNG support is not installed." >&2
fi
sed "s|^Exec=fastview|Exec=$HOME/.local/bin/fastview|" "$(dirname "$0")/fastview.desktop" > "$HOME/.local/share/applications/fastview.desktop"
here_icons="$here/hicolor"; [ -d "$here_icons" ] || here_icons="$here/../../assets/icon/out/hicolor"
if [ -d "$here_icons" ]; then
  mkdir -p "$HOME/.local/share/icons/hicolor"
  cp -r "$here_icons/." "$HOME/.local/share/icons/hicolor/"
  gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
fi
update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
for t in image/jpeg image/png image/gif image/webp image/bmp image/heic; do
  xdg-mime default fastview.desktop "$t"
done
echo "Installed. Check: xdg-mime query default image/png"
