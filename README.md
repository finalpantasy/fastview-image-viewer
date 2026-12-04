# fastview

A very small, very fast image viewer for Windows, macOS and Linux. One Rust workspace:

- `crates/core`: decoders (zune-jpeg, zune-png, zune-bmp, image-webp, gif; WIC on Windows and
  ImageIO on macOS for HEIC, AVIF, JXL, TIFF, ICO, RAW), prefetching cache, folder navigation,
  single-instance IPC.
- `crates/fastview`: the app. winit + softbuffer (CPU present, no GPU or UI toolkit), SIMD scaling
  with fast_image_resize.
- `crates/bench`: `fvbench`, the Windows benchmark and window-driving test tool.

## Use

```
fastview <image or folder>     open it, or hand it to the running window and exit
fastview --info <image>        JSON: path, width, height, format, bytes (no window, header only)
```

Keys: arrows / wheel next and previous, Home/End, Ctrl+wheel or +/- zoom, drag to pan, double click
toggles fit and 1:1, `0` fit, `1` actual size, `F`/F11 fullscreen, Ctrl+C copy, Delete to Recycle
Bin/Trash, Esc closes. Dropping a file on the window opens it.

Single instance: the first launch owns a named pipe (Windows) or Unix socket (macOS/Linux). Later
launches send their path, wait for an acknowledgement, and exit; they give up after 8 seconds so a
hung window can never pile up processes. When started from a script with captured output the window
detaches, so the caller is not blocked.

## Build and install

```
cargo build --release
powershell -File install\windows\install.ps1          # registers under Settings > Default apps
sh install/linux/install.sh                           # .desktop + xdg-mime
sh install/macos/make-app.sh                          # fastview.app with document types
```

Windows 11 will not let a program set itself as default; the script prints the clicks.
`FASTVIEW_INSTANCE=name` gives a private single-instance namespace (used by tests).
`FASTVIEW_TIMING=<file>` appends stage timings; `FASTVIEW_EXIT_AFTER_FIRST=1` quits after the first frame.

Not implemented: color management (ICC), EXIF orientation for non-JPEG formats, APNG animation.

## Notes

- HEIC decodes with the pure-Rust `heic` crate (tile-parallel), falling back to the OS codec
  (WIC / ImageIO). That crate is AGPL-3.0 or commercial: decide before publishing binaries.
- Animated GIFs stream one frame at a time (`GifPlayer`), so idle memory is one frame.

## License

Copyright (C) 2026 finalpantasy. Licensed under the GNU Affero General Public License,
version 3 or later (AGPL-3.0-or-later). See [LICENSE](LICENSE).
