<img src="assets/icon/out/icon-512.png" width="96" height="96" alt="FastView icon">

# FastView: Fast, Lightweight Image Viewer for Windows, macOS & Linux

[![Support me on Ko-fi](https://img.shields.io/badge/Ko--fi-buy%20me%20a%20coffee-FF5E5B?logo=ko-fi&logoColor=white)](https://ko-fi.com/finalpantasy)
![Made with Rust](https://img.shields.io/badge/made%20with-Rust-B7410E?logo=rust&logoColor=white)
![Windows, macOS, Linux](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-0078D4)
[![AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-555)](LICENSE)

**A small, fast replacement for Windows Photos that opens one window and gets your picture on screen.**

[Download the latest release](https://github.com/finalpantasy/fastview-image-viewer/releases/latest) · [Website](https://finalpantasy.github.io/fastview-image-viewer/)

![FastView showing a landscape picture on Windows 11](docs/media/hero.png)

## Speed compared with JPEGView

Time from launching the program to the picture appearing, in milliseconds (median of 25 launches; lower is better).

| Image | FastView 0.3.0 | JPEGView 1.3.46 |
|---|---:|---:|
| 4K JPEG | **143** | 338 |
| 48 MP JPEG | **302** | 870 |
| 8K PNG | **523** | 1354 |
| WebP | **263** | 397 |
| Animated GIF | 131 | not measured |
| HEIC | **327** | 645 |

- One Windows 11 PC with the CPU at 100% from other work. Your numbers will differ.
- The JPEG rows were measured on 0.3.0 in 30 alternating launches; AVIF opens in about 350 ms and JPEG XL in about 300 ms (measured with the PC in use); the PNG, WebP, GIF and HEIC rows on 0.2.0, whose handling of those formats did not change.
- Windows open on a hidden desktop during the test. The benchmark could not detect JPEGView's GIF there.
- Windows Photos cannot run on a hidden desktop. In the 0.1.0 test, with a different method, it took 1.0 to 1.5 seconds.
- Method and tools: [bench/README.md](bench/README.md).

Reopening after you close the window (Windows, the hidden process still running): the picture is repainted in 75 to 86 ms, against 115 ms for a cold start. The hidden process uses 0.4 to 1.1 MB of working set and 3 to 8 MB of private memory.

## Features

- Opens JPEG, PNG (including animated), GIF, WebP, BMP, HEIC, AVIF and JPEG XL itself; TIFF, ICO and camera RAW through the codecs installed in Windows or macOS.
- One window only. A second launch hands its file to the running window and exits, so a script cannot pile up processes.
- Next and previous through the folder, with the neighboring pictures loaded ahead.
- Zoom, pan, fit, actual size and fullscreen.
- Animated GIF and WebP playback.
- Copy to clipboard, and delete to the Recycle Bin or Trash.
- Rotate, flip and mark up, then save a copy or save over the original.
- EXIF orientation and ICC color profiles are applied.
- On Windows, closing the window keeps a hidden process ready so the next picture opens sooner.
- `--info` prints image details as JSON without opening a window.
- A Windows program of about 4 MB, plus a 5 MB library that loads only when you open an AVIF, JPEG XL or animated PNG.

![Zoomed in to 156 percent](docs/media/zoom.png)

![Animated GIF playing in FastView](docs/media/playback.gif)

## Keyboard and mouse

| Action | Keys |
|---|---|
| Next / previous image | Arrow keys, Ctrl+wheel, on-screen arrows |
| First / last image | Home, End |
| Zoom | Mouse wheel, `+`, `-` |
| Pan | Drag |
| Fit / actual size | `0` / `1`, double-click toggles |
| Fullscreen | `F` or F11 |
| Copy image | Ctrl+C |
| Delete to Recycle Bin / Trash | Delete |
| Image details | `I` |
| Rotate right / left | `R` or Ctrl+] / Shift+R or Ctrl+[ |
| Flip horizontal / vertical | `H` / `V` |
| Markup mode | `E` |
| Undo / redo markup | Ctrl+Z / Ctrl+Y |
| Save over the original | Ctrl+S |
| Save a copy | Ctrl+Shift+S |
| Leave markup, close | Esc |

## Editing and saving

In markup mode, `P` picks the pen, `M` the highlighter, `A` the arrow, `B` the box and `T` text. Keys `1` to `6` pick a color, and `[` and `]` change the width. The toolbar does the same with the mouse.

![Markup mode with a highlighter, arrow and box](docs/media/markup.png)

![Image details on the I key](docs/media/info.png)


- Ctrl+Shift+S writes `name (edited).ext` next to the original without a dialog, and numbers later copies.
- Ctrl+S first sends the original to the Recycle Bin or Trash, then writes the new file under the old name.
- A JPEG that is only rotated or flipped is saved losslessly, by changing its EXIF orientation tag. Programs that ignore that tag will show it unrotated.
- A JPEG with markup is re-encoded at about its original quality.
- Formats FastView cannot write, such as GIF and HEIC, are saved as a PNG copy and the original stays. Animations cannot be edited.
- 16-bit PNGs are saved as 8-bit.

## Staying warm (Windows)

Closing the window hides it, and the process waits 30 minutes for the next picture before it exits. `fastview --quit` ends it now. `--idle-minutes N` changes the wait (0 means no limit), and `--no-resident` or `FASTVIEW_RESIDENT=0` turns it off.

## Install

### Windows

1. Download `fastview-0.3.0-windows-x64.zip` from [Releases](https://github.com/finalpantasy/fastview-image-viewer/releases/latest) and unzip it.
2. In that folder, run `powershell -ExecutionPolicy Bypass -File install.ps1`.

It installs for your account only (no admin rights) and registers FastView as an image viewer. Add `-AddToPath` to use `fastview` in any terminal, and `-Uninstall` to remove it.

**Set it as the default.** Windows 11 does not let programs do this, so do it once yourself:

1. Open Settings > Apps > Default apps.
2. Search for `fastview` and open it.
3. Click `.jpg`, choose fastview and click Set default. Repeat for the other types you want.

### Linux (x86_64)

1. Download `fastview-0.3.0-linux-x86_64.tar.gz` and extract it.
2. Run `sh install.sh`. It copies the program to `~/.local/bin`, adds a desktop entry and sets it as the default for common image types with `xdg-mime`.

The binary was built on Ubuntu with glibc 2.43, so it needs a recent distribution; on older ones, build from source. HEIC works on Linux through the built-in decoder. TIFF and RAW are not supported there.

### macOS (build from source)

macOS is untested. The code passes a compile check for Apple silicon, but nobody has run it and no macOS binary is published.

```
cargo build --release
sh install/macos/make-app.sh
```

Then pick an image in Finder, choose Get Info, set "Open with" to fastview and click Change All.

## Build from source

```
cargo build --release
```

JPEG decoding uses libjpeg-turbo, compiled from source on Windows and Linux, so the build needs CMake, a C compiler and, on x86, NASM. `cargo build --release` produces `fastview` and, beside it, the decoder library `fastview_codecs` (`.dll`, `.so` or `.dylib`); keep the two files together.

The workspace has these crates: `crates/core` (decoders, cache, folder navigation, single instance), `crates/codecs` (AVIF, JPEG XL and animated PNG, loaded on first use), `crates/fastview` (the window, using winit and softbuffer with SIMD scaling) and `crates/bench` (the Windows benchmark tool).

## For scripts and agents

```
fastview --info photo.jpg
{"path":"photo.jpg","width":3840,"height":2160,"format":"jpeg","bytes":3225479}
```

`--info` reads the header only and never opens a window. `fastview <file or folder>` returns at once when its output is captured. Set `FASTVIEW_INSTANCE=name` for a private single-instance namespace in tests.

## Not implemented yet

Animated AVIF and JPEG XL (only the first picture is shown) and HDR tone mapping.

## License

Copyright (C) 2026 finalpantasy. Licensed under the [GNU Affero General Public License, version 3 or later](LICENSE). HEIC decoding uses the AGPL [`heic`](https://crates.io/crates/heic) crate. HEVC may be covered by patents in some countries.

JPEG decoding uses [libjpeg-turbo](https://libjpeg-turbo.org/); this software is based in part on the work of the Independent JPEG Group.
