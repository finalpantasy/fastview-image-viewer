#!/bin/sh
# Build fastview.app around a release binary. Usage: make-app.sh [path-to-fastview] [out-dir]
set -e
bin="${1:-$(dirname "$0")/../../target/release/fastview}"
out="${2:-.}/fastview.app"
rm -rf "$out"
mkdir -p "$out/Contents/MacOS" "$out/Contents/Resources"
icns="$(dirname "$0")/../../assets/icon/out/fastview.icns"
[ -f "$icns" ] || icns="$(dirname "$0")/fastview.icns"
[ -f "$icns" ] && cp "$icns" "$out/Contents/Resources/fastview.icns"
cp "$bin" "$out/Contents/MacOS/fastview"
# AVIF, JPEG XL and animated PNG decoders, loaded only when such a file is opened.
cp "$(dirname "$bin")/libfastview_codecs.dylib" "$out/Contents/MacOS/"
cat > "$out/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>fastview</string>
  <key>CFBundleIdentifier</key><string>dev.fastview.app</string>
  <key>CFBundleExecutable</key><string>fastview</string>
  <key>CFBundleVersion</key><string>0.3.0</string>
  <key>CFBundleShortVersionString</key><string>0.3.0</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>fastview</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleDocumentTypes</key><array>
    <dict>
      <key>CFBundleTypeName</key><string>Image</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array>
        <string>public.jpeg</string><string>public.png</string><string>com.compuserve.gif</string>
        <string>org.webmproject.webp</string><string>com.microsoft.bmp</string>
        <string>public.heic</string><string>public.heif</string><string>public.avif</string>
        <string>public.tiff</string><string>com.microsoft.ico</string>
      </array>
    </dict>
  </array>
</dict></plist>
PLIST
echo "Built $out. Set as default: select an image in Finder, Cmd+I, Open with: fastview, Change All..."
