# Deadlock Timers

A lightweight Wayland match timer overlay/companion for Deadlock built in Rust and `egui`, designed for Hyprland with Unix socket IPC and persistent settings.

## Preview

![Deadlock Timers Preview](assets/preview.png)

## Features

- Real-time match timers for Deadlock
- Local control via Linux `UnixDatagram` socket IPC
- Persistent window and timer preferences saved in `prefs.txt`
- Application sockets to adjust various application functions for keybinds

## Compiling from Source

### Prerequisites
- Rust toolchain (`rustc` and `cargo`) — install via [rustup](https://rustup.rs/)
- Wayland / X11 development libraries required by `eframe`/`egui` (on Arch/CachyOS: `wayland`, `libxkbcommon`, `mesa`)

### Build and Run
1. Clone the repository:
   ```bash
   git clone [https://github.com/joshua-redfield/deadlock-timers.git](https://github.com/joshua-redfield/deadlock-timers.git)
   cd deadlock-timers
   cargo build --release

## Command line options for keybinds
```deadlock-timers msg start - starts clock
deadlock-timers msg pause - pauses clock
deadlock-timers msg stop - stops clock
deadlock-timers msg toggle - toggles start/stop for clock
deadlock-timers msg reset - resets timer for a new match
deadlock-timers msg mid_Boss - logs midboss death and adds dynamic respawn timer
deadlock-timers msg sinners - Adds a dynamic Sinner's Sacrifice respawn timer
deadlock-timers msg t3 - Adds a dynamic T3 neutral camp respawn timer
deadlock-timers msg t2 - Adds a dynamic T2 neutral camp respawn timer
deadlock-timers msg rift - Adds a dynamic Unstable Rift respawn timer