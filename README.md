# VLC Oxide

[![Windows](https://img.shields.io/badge/Windows-0078d4?style=flat&logo=windows&logoColor=white)](https://github.com/SubmitCodes/vlc-oxide/releases)
[![Rust](https://img.shields.io/badge/Rust-Tauri%20v2-orange?style=flat&logo=rust&logoColor=white)](https://tauri.app)
[![License](https://img.shields.io/badge/license-AGPL--3.0--only-green?style=flat)](LICENSE)

An ultra-lightweight **Rust + Tauri v2** Discord Rich Presence app for VLC Media Player.

> **Attribution & Lineage:** VLC Oxide is an unofficial Rust + Tauri v2 port of [valentin-marquez/vlc-rpc](https://github.com/valentin-marquez/vlc-rpc) (`v5.1.0`, `AGPL-3.0-only`). It reuses the React/Tailwind UI, design, and feature set from `vlc-rpc` while replacing the entire Electron main process and runtime with a native Rust backend and on-demand WebView2 window lifecycle.

## Why VLC Oxide?

Electron ships an embedded Chromium browser and Node.js runtime that stay resident in memory even when the app is minimized to the system tray. VLC Oxide runs the entire VLC poller, Discord IPC client, metadata/artwork resolvers, and system tray natively in Rust — and **destroys the WebView2 window completely** when minimized or closed to the tray, recreating it on demand when you click the tray icon.

### Measured Footprint (Windows 11, Live VLC + Discord Connected)

| Metric | Upstream Electron (`vlc-rpc`) | **VLC Oxide (Rust + Tauri v2)** | Reduction |
| --- | --- | --- | --- |
| **Idle Tray RAM (Private WS)** | 112.2 MB | **2.84 MB** | **-97.5% (~40x less)** |
| **Idle Tray Committed RAM** | 337.3 MB | **4.60 MB** | **-98.6% (~73x less)** |
| **Background Processes in Tray** | 4 | **1** *(0 WebView2 / 0 GPU)* | **-75%** |
| **Standalone Binary Size** | 74.65 MB *(+ temp extract)* | **7.07 MB** *(single exe)* | **-90.5% (~10.6x smaller)** |
| **Cold Start -> VLC + Discord Ready** | ~2-4 s | **~54 ms** | **~40x faster** |

## Features

Full feature parity with upstream `vlc-rpc v5.1.0`:

- **Native Discord Rich Presence IPC:** Direct Windows Named Pipe (`\\.\pipe\discord-ipc-0..9`) / Unix socket client with exponential reconnect backoff (`5s -> 60s`), `Listening` / `Watching` activity types, live progress timestamps, `Hide activity when paused`, single-character label padding, and temporary RPC disable (`15m` / `1h` / `2h`).
- **VLC HTTP Integration:** Automatic `vlcrc` configuration reader/writer, keep-alive loopback polling with idle backoff, and language-independent video resolution detection.
- **Metadata & Artwork Resolution:**
  - **Audio:** Embedded cover extraction & parallel upload race (`x0.at`, `catbox.moe`, `uguu.se`, `0x0.st`, `tempfile.org`), iTunes Search, MusicBrainz + Cover Art Archive, and optional `fpcalc` / AcoustID acoustic fingerprinting.
  - **Video / Anime:** Release filename parser + AniList GraphQL lookup and fuzzy scorer.
  - **Manual Overrides:** Per-show, per-album, or per-file overrides with live cover URL verification.
- **Drag-and-Drop Presence Layout Editor:** Customize every line of music and video Discord presence cards.
- **Drop-In Config Compatibility:** Reads and writes `%APPDATA%\vlc-rpc\` (`vlc-rpc-config.json`, `overrides.json`), so existing `vlc-rpc` users keep their VLC port, password, layouts, and overrides immediately.
- **True Zero-WebView Tray Mode:** Closing or minimizing to tray releases WebView2 and drops back to the single ~3 MB Rust process.

## Requirements

- **Windows 10 / 11 (64-bit)** with Microsoft Edge WebView2 Runtime (pre-installed on Windows 11 and modern Windows 10).
- **VLC Media Player** (VLC Oxide can enable VLC's HTTP interface for you automatically).
- **Discord desktop app** with **Activity Privacy -> Display current activity as a status message** enabled.

*(Windows is the primary tested target; cross-platform code paths exist for macOS/Linux IPC and config paths but have not yet been verified on those platforms.)*

## Building from Source

Prerequisites: [Rust](https://rustup.rs/) (stable) and [Node.js](https://nodejs.org/) (20+).

```bash
# Install frontend dependencies
npm install

# Run frontend typecheck + production build
npm run build

# Run Rust unit tests
cd src-tauri && cargo test && cd ..

# Build standalone release executable (src-tauri/target/release/vlc-oxide.exe)
npx tauri build --no-bundle

# Or build full Windows NSIS installer + executable
npx tauri build
```

## License & Credits

Licensed under **[AGPL-3.0-only](LICENSE)** — the same license as upstream [valentin-marquez/vlc-rpc](https://github.com/valentin-marquez/vlc-rpc). See [NOTICE](NOTICE) for full copyright attribution and a summary of changes.
