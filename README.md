# Deadlock Timers

A lightweight Wayland match timer overlay/companion for Deadlock built in Rust and `egui`, designed for Hyprland with Unix socket IPC and persistent settings.

## Preview

![Deadlock Timers Preview](assets/preview.png)

## Features

- Real-time match timers for Deadlock
- Local control via Linux `UnixDatagram` socket IPC
- Persistent window and timer preferences saved in `prefs.txt`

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

## Setting up hotkeys on Hyprland
- hl.bind("SUPER + F10", hl.dsp.exec_cmd('printf "start" | socat - UNIX-SENDTO:/tmp/deadlock_timers.sock'))
- hl.bind("SUPER + F11", hl.dsp.exec_cmd('printf "reset" | socat - UNIX-SENDTO:/tmp/deadlock_timers.sock'))