# AirDeck — Native Linux Broadcast Media Player & TV Channel Engine

AirDeck is a lightweight native desktop media player for Linux (targeting Linux Mint / GTK4 environments) written in **Rust + libmpv**. It combines fast startup, low resource overhead, and effortless local/stream playback with a signature personal TV channel engine featuring ordered rundowns, gapless transitions, multi-clip commercial/interlude pods, hardware-composited broadcast overlays, and TV casting.

## Architecture

AirDeck is structured as a decoupled Cargo workspace:

- **`crates/airdeck-core`** — Pure-Rust headless engine with **zero UI dependencies**:
  - `mpv_ffi` / `mpv`: Direct C FFI bindings to `libmpv` (hardware-accelerated OpenGL render context, gapless playlist prefetching, PipeWire/PulseAudio audio routing, broad container/stream decoding).
  - `rundown`: Ordered rundown & standard player queue scheduler (reordering, direct TAKE selection, gapless prefetch lookahead, missing-file guards).
  - `commercial`: Commercial break & multi-clip pod state machine (scheduled intervals, on-demand `<= 01:30` pods, clip rotation, real-time countdown, smooth return to active program).
  - `indexer`: Zero-cloud local directory indexer, automatic commercial/interlude folder classification, `ffprobe` duration probing, and startup path re-binding for moved/missing files.
  - `persistence`: Atomic XDG JSON schedule storage (`~/.config/airdeck/schedule.json`) with import/export support.
  - `cast`: TV casting & external display manager (secondary HDMI/DP display fullscreen output, SSDP UPnP/DLNA discovery & AVTransport SOAP control, mDNS Chromecast discovery, built-in local HTTP Range media relay, resilient disconnect/unavailable handling).
  - `engine`: Unified thread-safe `AirDeckCore` command dispatcher, snapshot reader, and `CoreEvent` broadcast bus.
- **`crates/airdeck-gtk`** (`airdeck` binary) — Native **GTK4** desktop player:
  - Stage-first 95%+ dark high-contrast viewport embedding `libmpv` via `GtkGLArea` with a custom **GLSL CRT / Scanline post-processing shader** (`FULL` / `SUBTLE` / `OFF`).
  - Broadcast overlays: Lower-Third Chyron (slides in at segment start, auto-dismisses after ~4s), Channel Bug (`70%` / `30%` / `OFF`), and Commercial Break Countdown Banner.
  - Auto-hiding Transport HUD (fades out after ~2.5s of pointer/keyboard inactivity) with scrubbable timeline.
  - Seamless secondary-display fullscreen TV output window (reparents the live OpenGL stage onto the TV monitor with clean-feed option while keeping the main window responsive as a control deck).
- **`crates/airdeck-tui`** (`airdeck-tui` binary) — Lightweight **Ratatui** terminal broadcast deck wired to the exact same `AirDeckCore`.

## Linux Mint / Ubuntu Dependencies

```bash
sudo apt-get install -y libmpv-dev libgtk-4-dev libepoxy-dev libgl1-mesa-dev pkg-config ffmpeg
```

## Build & Run

```bash
# Build all binaries (GTK4 desktop player + Ratatui TUI)
cargo build --release --workspace

# Run the native GTK4 desktop player
cargo run -p airdeck-gtk --bin airdeck -- --folder ~/Videos

# Run in Standard Media Player Mode with a file or stream URL
cargo run -p airdeck-gtk --bin airdeck -- --mode standard /path/to/video.mp4

# Run the lightweight Ratatui terminal frontend
cargo run -p airdeck-tui --bin airdeck-tui -- --folder ~/Videos

# Run unit + real libmpv integration tests
cargo test --workspace
```

## Keyboard-First Hotkeys (Desktop Player)

| Key | Action |
| --- | --- |
| `Space` | Play / Pause |
| `F` / `F11` | Toggle Fullscreen / TV Mode (`Esc` exits) |
| `Left` / `Right` | Seek -5s / +5s (`Shift` for -30s / +30s) |
| `N` / `P` (or `PgDn`/`PgUp`) | Next / Previous segment |
| `B` | Trigger commercial break pod / Return to Air |
| `O` | Cycle Channel Bug opacity (`70%` → `30%` → `OFF`) |
| `C` | Cycle CRT / Scanline shader (`FULL` → `SUBTLE` → `OFF`) |
| `L` | Trigger Lower-Third Chyron |
| `M` | Toggle Mute |
| `R` / `Tab` | Toggle Rundown & Library drawer |
| `G` | Toggle Channel / Rundown Mode vs. Standard Player Mode |
| `T` | Open Cast to TV selector |
| `1`–`9` | Direct TAKE segment 1–9 in rundown |
