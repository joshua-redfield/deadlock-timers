use eframe::egui;
use rodio::{
    OutputStream, Sink,
    source::{SineWave, Source},
};
use std::collections::HashSet;
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

// Groups match events into broad types so users can filter, color-code, and gate audio alerts together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Category {
    Jungle,
    Powerups,
    Objectives,
    UrnRiftMid,
    Troopers,
}

impl Category {
    // Lists every event category in display order for UI checkboxes and preference loops.
    fn all() -> &'static [Category] {
        &[
            Category::Jungle,
            Category::Powerups,
            Category::Objectives,
            Category::UrnRiftMid,
            Category::Troopers,
        ]
    }

    // Returns the stable key name written to prefs.txt for saving and loading category toggles.
    fn key(&self) -> &'static str {
        match self {
            Category::Jungle => "cat_jungle",
            Category::Powerups => "cat_powerups",
            Category::Objectives => "cat_objectives",
            Category::UrnRiftMid => "cat_urn_rift_mid",
            Category::Troopers => "cat_troopers",
        }
    }

    // Returns the human-readable label shown next to each category filter checkbox in the UI.
    fn name(&self) -> &'static str {
        match self {
            Category::Jungle => "Jungle & Sinners",
            Category::Powerups => "Bridge & Statues",
            Category::Objectives => "Guardians & Walkers",
            Category::UrnRiftMid => "Urn, Rift & Mid Boss",
            Category::Troopers => "Trooper Cadence",
        }
    }

    // Assigns a distinct accent color for timeline markers, event titles, and active category labels.
    fn color(&self) -> egui::Color32 {
        match self {
            Category::Jungle => egui::Color32::from_rgb(74, 222, 128),
            Category::Powerups => egui::Color32::from_rgb(96, 165, 250),
            Category::Objectives => egui::Color32::from_rgb(248, 113, 113),
            Category::UrnRiftMid => egui::Color32::from_rgb(251, 191, 36),
            Category::Troopers => egui::Color32::from_rgb(192, 132, 252),
        }
    }
}

// Holds user-configurable filter and audio alert settings loaded from and saved to disk.
#[derive(Debug, Clone)]
struct SavedPrefs {
    enabled_categories: HashSet<Category>,
    enable_60s_beep: bool,
    enable_spawn_beep: bool,
    custom_warn_sec: f32,
    volume: f32,
}

impl Default for SavedPrefs {
    // Builds sensible starter settings with all categories enabled and audio cues turned on at 80% volume.
    fn default() -> Self {
        let mut enabled_categories = HashSet::new();
        for &cat in Category::all() {
            enabled_categories.insert(cat);
        }
        Self {
            enabled_categories,
            enable_60s_beep: true,
            enable_spawn_beep: true,
            custom_warn_sec: 30.0,
            volume: 0.8,
        }
    }
}

// Represents external control actions sent over the Unix socket from CLI commands or Hyprland binds.
#[derive(Debug, Clone, Copy)]
enum RemoteCommand {
    Start,
    Pause,
    Toggle,
    Reset,
    MidBoss,
    Sinners,
    T3,
    T2,
    Rift,
}

// Represents UI-triggered timer mutations sent to the background timer worker thread.
#[derive(Debug, Clone)]
enum TimerControl {
    Remote(RemoteCommand),
    AdjustTime(f32),
    AddDynamic {
        offset_sec: f32,
        title: String,
        detail: String,
        cat: Category,
    },
    UpdatePrefs(SavedPrefs),
}

// Carries a read-only snapshot of live match state from the timer worker thread to the egui UI.
#[derive(Debug, Clone)]
struct TimerSnapshot {
    running: bool,
    match_time_sec: f32,
    mid_boss_kills: u32,
    events: Vec<GameEvent>,
}

// Builds the Unix domain socket path inside XDG_RUNTIME_DIR, falling back to /tmp when unset.
fn socket_file_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    runtime_dir.join("deadlock_timers.sock")
}

// Sends a single command string to the running timer instance over its Unix datagram socket.
fn send_remote_command(cmd: &str) -> Result<(), String> {
    let sock_path = socket_file_path();
    let socket = UnixDatagram::unbound()
        .map_err(|e| format!("Failed to create unbound socket: {e}"))?;
    socket
        .send_to(cmd.as_bytes(), &sock_path)
        .map_err(|e| format!("Failed to send to {}: {e}", sock_path.display()))?;
    Ok(())
}

// Spawns a background thread that listens on the Unix socket and exits cleanly when shutdown is signaled.
fn spawn_control_listener(timer_tx: Sender<TimerControl>, shutdown: Arc<AtomicBool>) {
    thread::spawn(move || {
        let sock_path = socket_file_path();
        // Remove any leftover socket file from a previous run so bind does not fail with address in use.
        let _ = fs::remove_file(&sock_path);

        let Ok(socket) = UnixDatagram::bind(&sock_path) else {
            eprintln!(
                "Warning: Could not bind Unix control socket at {}.",
                sock_path.display()
            );
            return;
        };

        // Use a short read timeout so the listener checks the shutdown flag without blocking exit forever.
        let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));

        let mut buf = [0_u8; 64];
        while !shutdown.load(Ordering::Relaxed) {
            match socket.recv_from(&mut buf) {
                Ok((len, _)) => {
                    // Normalize whitespace and casing so CLI invocations like "Mid_Boss\n" still match cleanly.
                    let cmd = std::str::from_utf8(&buf[..len])
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    let parsed = match cmd.as_str() {
                        "start" => Some(RemoteCommand::Start),
                        "pause" | "stop" => Some(RemoteCommand::Pause),
                        "toggle" => Some(RemoteCommand::Toggle),
                        "reset" => Some(RemoteCommand::Reset),
                        "mid_boss" | "midboss" => Some(RemoteCommand::MidBoss),
                        "sinners" => Some(RemoteCommand::Sinners),
                        "t3" => Some(RemoteCommand::T3),
                        "t2" => Some(RemoteCommand::T2),
                        "rift" => Some(RemoteCommand::Rift),
                        _ => None,
                    };
                    if let Some(remote_cmd) = parsed {
                        let _ = timer_tx.send(TimerControl::Remote(remote_cmd));
                    }
                }
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        || err.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }
        }

        // Clean up the socket file on exit so stale sockets are not left behind in runtime_dir.
        let _ = fs::remove_file(&sock_path);
    });
}

// Resolves ~/.config/deadlock_timers/prefs.txt using XDG_CONFIG_HOME or HOME with a /tmp fallback.
fn config_file_path() -> PathBuf {
    let base_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));

    base_dir.join("deadlock_timers").join("prefs.txt")
}

// Parses simple key=value boolean strings from prefs.txt into an Option<bool>.
fn parse_bool_flag(val: &str) -> Option<bool> {
    match val {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

// Reads saved preferences from disk and clamps numeric values to safe ranges while ignoring bad lines.
fn load_prefs() -> SavedPrefs {
    let mut prefs = SavedPrefs::default();
    let Ok(content) = fs::read_to_string(config_file_path()) else {
        return prefs;
    };

    for line in content.lines() {
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();

        if key == "beep_60s" {
            if let Some(enabled) = parse_bool_flag(val) {
                prefs.enable_60s_beep = enabled;
            }
        } else if key == "beep_spawn" {
            if let Some(enabled) = parse_bool_flag(val) {
                prefs.enable_spawn_beep = enabled;
            }
        } else if key == "warn_sec" {
            if let Ok(sec) = val.parse::<f32>() {
                if sec.is_finite() {
                    prefs.custom_warn_sec = sec.clamp(30.0, 60.0);
                }
            }
        } else if key == "volume" {
            if let Ok(vol) = val.parse::<f32>() {
                if vol.is_finite() {
                    prefs.volume = vol.clamp(0.0, 1.0);
                }
            }
        } else if let Some(enabled) = parse_bool_flag(val) {
            for &cat in Category::all() {
                if cat.key() == key {
                    if enabled {
                        prefs.enabled_categories.insert(cat);
                    } else {
                        prefs.enabled_categories.remove(&cat);
                    }
                }
            }
        }
    }

    prefs
}

// Writes all current preferences out to prefs.txt, creating parent directories if needed.
fn write_prefs_to_disk(prefs: &SavedPrefs) {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }

    let mut lines = Vec::new();
    for &cat in Category::all() {
        let flag = if prefs.enabled_categories.contains(&cat) {
            "1"
        } else {
            "0"
        };
        lines.push(format!("{}={}", cat.key(), flag));
    }
    lines.push(format!(
        "beep_60s={}",
        if prefs.enable_60s_beep { "1" } else { "0" }
    ));
    lines.push(format!(
        "beep_spawn={}",
        if prefs.enable_spawn_beep { "1" } else { "0" }
    ));
    lines.push(format!("warn_sec={}", prefs.custom_warn_sec));
    lines.push(format!("volume={}", prefs.volume));

    let _ = fs::write(path, lines.join("\n") + "\n");
}

// Spawns a dedicated background worker thread so preference disk writes never block the UI thread.
fn spawn_prefs_worker() -> Sender<SavedPrefs> {
    let (tx, rx) = mpsc::channel::<SavedPrefs>();
    thread::spawn(move || {
        while let Ok(mut latest) = rx.recv() {
            // Drain any queued newer preference updates so only the most recent state is written.
            while let Ok(newer) = rx.try_recv() {
                latest = newer;
            }
            write_prefs_to_disk(&latest);
        }
    });
    tx
}

// Converts non-negative seconds into a zero-padded MM:SS string for clocks and countdowns.
fn format_mm_ss(sec: f32) -> String {
    let total = sec.max(0.0).floor() as u32;
    format!("{:02}:{:02}", total / 60, total % 60)
}

// Stores a scheduled or dynamically logged match event along with its pre-formatted timestamp label.
#[derive(Debug, Clone)]
struct GameEvent {
    id: usize,
    time_sec: f32,
    time_label: String,
    title: String,
    detail: String,
    category: Category,
}

impl GameEvent {
    // Creates a GameEvent and pre-formats time_label once so rendering does not reformat every frame.
    fn new(
        id: usize,
        time_sec: f32,
        title: impl Into<String>,
        detail: impl Into<String>,
        category: Category,
    ) -> Self {
        Self {
            id,
            time_sec,
            time_label: format_mm_ss(time_sec),
            title: title.into(),
            detail: detail.into(),
            category,
        }
    }
}

// Identifies the three audio alert stages an event can reach as the match clock approaches it.
#[derive(Debug, Clone, Copy)]
enum CueType {
    PreWarn60,
    PreWarn30,
    Spawn,
}

// Packages an alert cue and the current volume slider level to send to the audio worker thread.
struct AudioCommand {
    cue: CueType,
    volume: f32,
}

// Generates a finite sine-wave tone at a given frequency, duration in milliseconds, and amplitude gain.
fn make_tone(freq: f32, ms: u64, gain: f32) -> impl Source<Item = f32> {
    SineWave::new(freq)
        .take_duration(Duration::from_millis(ms))
        .amplify(gain)
}

// Runs rodio audio playback on a background thread and stops cleanly when shutdown is requested.
fn spawn_audio_thread(shutdown: Arc<AtomicBool>) -> Sender<AudioCommand> {
    let (tx, rx) = mpsc::channel::<AudioCommand>();
    thread::spawn(move || {
        let Ok((_stream, stream_handle)) = OutputStream::try_default() else {
            eprintln!("Warning: Could not initialize audio output device.");
            return;
        };

        while !shutdown.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(cmd) => {
                    if let Ok(sink) = Sink::try_new(&stream_handle) {
                        sink.set_volume(cmd.volume);
                        match cmd.cue {
                            CueType::PreWarn60 => {
                                sink.append(make_tone(523.25, 140, 0.25));
                            }
                            CueType::PreWarn30 => {
                                // Use a low-frequency tone with 0.0 gain for silence because SineWave::new(0.0) panics.
                                sink.append(make_tone(659.25, 110, 0.30));
                                sink.append(make_tone(110.0, 50, 0.0));
                                sink.append(make_tone(783.99, 140, 0.30));
                            }
                            CueType::Spawn => {
                                sink.append(make_tone(1046.50, 220, 0.35));
                            }
                        }
                        sink.detach();
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    tx
}

// Builds the default 60-minute schedule of one-time scaling milestones and repeating spawn timers.
fn build_default_schedule() -> Vec<GameEvent> {
    let mut events = Vec::new();
    let mut id = 1;
    let mut add = |min: u32, sec: u32, title: &str, detail: &str, cat: Category| {
        events.push(GameEvent::new(
            id,
            (min * 60 + sec) as f32,
            title.to_string(),
            detail,
            cat,
        ));
        id += 1;
    };

    // Add fixed match milestones and objective/creep scaling breakpoints.
    add(2, 0, "T1 Jungle Camps", "Small camps spawn (1:25 respawn after clear)", Category::Jungle);
    add(3, 0, "Boxes & Golden Statues", "Breakables spawn across map (3:00 respawn)", Category::Jungle);
    add(3, 0, "Guardians: 25% Resist", "Down from 50% initial bullet/spirit resist", Category::Objectives);
    add(5, 0, "T2 Jungle Camps", "Medium camps spawn (4:50 respawn after clear)", Category::Jungle);
    add(6, 0, "Guardians: 0% Resist", "Guardians now take full damage", Category::Objectives);
    add(8, 0, "T3 Jungle & Sinner's Sacrifice", "Large camps (5:35) & Punch machines (5:00)", Category::Jungle);
    add(9, 0, "Walkers: 0% Resist", "Walkers lose 65% initial resist; Guardians +25% dmg taken", Category::Objectives);
    add(10, 0, "Mid Boss Pit Boxes & Egg Upgrade", "Pit crates spawn; Golden Statues upgrade (15 -> 20 HP)", Category::Powerups);
    add(11, 0, "Unstable Rift Window Opens", "First Rift spawns between 11:00 and 13:00", Category::UrnRiftMid);
    add(12, 0, "Guardians: +50% Dmg Taken", "Guardians melt rapidly past 12:00", Category::Objectives);
    add(18, 0, "Walkers: +65% Dmg Taken", "Walkers take heavy amplified damage", Category::Objectives);
    add(20, 0, "Trooper Waves: Every 25s", "Lane creep cadence speeds up (from 30s)", Category::Troopers);
    add(30, 0, "Golden Statues: Max Tier", "Statue buffs reach max tier (30 HP / T3 buffs)", Category::Powerups);
    add(35, 0, "Trooper Waves: Every 20s", "Late-game hyper wave cadence", Category::Troopers);

    // Add bridge powerup spawns every five minutes from 05:00 to 60:00.
    for m in (5..=60).step_by(5) {
        add(
            m,
            0,
            "Bridge Powerups",
            "Buffs spawn on side bridges (2:40 duration)",
            Category::Powerups,
        );
    }

    // Add Soul Urn spawns every five minutes starting at 10:00, alternating yellow and green lanes.
    for m in (10..=60).step_by(5) {
        let side = if m % 10 == 0 { "YELLOW Lane" } else { "GREEN Lane" };
        add(
            m,
            0,
            &format!("Soul Urn ({})", side),
            "Spawns on clock unless previous urn is still held",
            Category::UrnRiftMid,
        );
    }

    // Sort chronologically so upcoming countdowns and timeline markers render in time order.
    events.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
    events
}

// Holds mutable worker-owned match clock state, schedule events, preferences, and cue tracking.
struct TimerWorkerState {
    running: bool,
    accumulated_sec: f32,
    clock_epoch: Instant,
    match_time_sec: f32,
    events: Vec<GameEvent>,
    next_dynamic_id: usize,
    prefs: SavedPrefs,
    fired_cues: HashSet<(usize, u8)>,
    mid_boss_kills: u32,
}

impl TimerWorkerState {
    // Initializes worker-owned match state from saved preferences and the default event schedule.
    fn new(start_immediately: bool, prefs: SavedPrefs) -> Self {
        let now = Instant::now();
        Self {
            running: start_immediately,
            accumulated_sec: 0.0,
            clock_epoch: now,
            match_time_sec: 0.0,
            events: build_default_schedule(),
            next_dynamic_id: 10_000,
            prefs,
            fired_cues: HashSet::new(),
            mid_boss_kills: 0,
        }
    }

    // Computes total match seconds from real wall time so hidden/unmapped windows keep accurate time.
    fn sync_match_time(&mut self, now: Instant) {
        if self.running {
            let elapsed = now.saturating_duration_since(self.clock_epoch).as_secs_f32();
            self.match_time_sec = (self.accumulated_sec + elapsed).max(0.0);
        } else {
            self.match_time_sec = self.accumulated_sec.max(0.0);
        }
    }

    // Starts or resumes the match clock from the current Instant without losing prior accumulated time.
    fn start_clock(&mut self) {
        let now = Instant::now();
        if !self.running {
            self.clock_epoch = now;
            self.running = true;
        }
        self.sync_match_time(now);
    }

    // Pauses the match clock and locks elapsed wall time into accumulated_sec.
    fn pause_clock(&mut self) {
        let now = Instant::now();
        if self.running {
            let elapsed = now.saturating_duration_since(self.clock_epoch).as_secs_f32();
            self.accumulated_sec = (self.accumulated_sec + elapsed).max(0.0);
            self.running = false;
        }
        self.clock_epoch = now;
        self.match_time_sec = self.accumulated_sec;
    }

    // Restores the match clock to 00:00, clears dynamic timers and fired cues, and reloads the base schedule.
    fn reset_match(&mut self) {
        let now = Instant::now();
        self.running = false;
        self.accumulated_sec = 0.0;
        self.clock_epoch = now;
        self.match_time_sec = 0.0;
        self.fired_cues.clear();
        self.mid_boss_kills = 0;
        self.events = build_default_schedule();
    }

    // Nudges match time by delta seconds and re-enables cues for events moved ahead of the clock.
    fn adjust_time(&mut self, delta: f32) {
        let now = Instant::now();
        if self.running {
            let elapsed = now.saturating_duration_since(self.clock_epoch).as_secs_f32();
            self.accumulated_sec = (self.accumulated_sec + elapsed + delta).max(0.0);
            self.clock_epoch = now;
        } else {
            self.accumulated_sec = (self.accumulated_sec + delta).max(0.0);
        }
        self.match_time_sec = self.accumulated_sec;

        self.fired_cues.retain(|&(id, _stage)| {
            self.events
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.time_sec < self.match_time_sec)
                .unwrap_or(false)
        });
    }

    // Adds a custom respawn event offset from the current match clock and re-sorts the event list.
    fn add_dynamic_timer(
        &mut self,
        offset_sec: f32,
        title: impl Into<String>,
        detail: impl Into<String>,
        cat: Category,
    ) {
        self.events.push(GameEvent::new(
            self.next_dynamic_id,
            self.match_time_sec + offset_sec,
            title,
            detail,
            cat,
        ));
        self.next_dynamic_id += 1;
        self.events.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
    }

    // Schedules the next Mid Boss respawn using scaling intervals (7m, 6m, then 5m) and increments kill count.
    fn log_mid_boss_kill(&mut self) {
        let mid_respawn = match self.mid_boss_kills {
            0 => 420.0,
            1 => 360.0,
            _ => 300.0,
        };
        self.mid_boss_kills += 1;
        self.add_dynamic_timer(
            mid_respawn,
            format!("Mid Boss Respawn (#{})", self.mid_boss_kills + 1),
            "Rejuvenator pit respawns",
            Category::UrnRiftMid,
        );
    }

    // Applies a control command received from the socket listener or UI buttons.
    fn apply_control(&mut self, ctrl: TimerControl) {
        match ctrl {
            TimerControl::Remote(cmd) => match cmd {
                RemoteCommand::Start => self.start_clock(),
                RemoteCommand::Pause => self.pause_clock(),
                RemoteCommand::Toggle => {
                    if self.running {
                        self.pause_clock();
                    } else {
                        self.start_clock();
                    }
                }
                RemoteCommand::Reset => self.reset_match(),
                RemoteCommand::MidBoss => self.log_mid_boss_kill(),
                RemoteCommand::Sinners => self.add_dynamic_timer(
                    300.0,
                    "Sinner's Sacrifice Respawn",
                    "Punch machines back up",
                    Category::Jungle,
                ),
                RemoteCommand::T3 => self.add_dynamic_timer(
                    335.0,
                    "T3 Camp Respawn",
                    "Large neutral camp respawns",
                    Category::Jungle,
                ),
                RemoteCommand::T2 => self.add_dynamic_timer(
                    290.0,
                    "T2 Camp Respawn",
                    "Medium neutral camp respawns",
                    Category::Jungle,
                ),
                RemoteCommand::Rift => self.add_dynamic_timer(
                    420.0,
                    "Next Unstable Rift (~7m)",
                    "Approximate next Rift spawn",
                    Category::UrnRiftMid,
                ),
            },
            TimerControl::AdjustTime(delta) => self.adjust_time(delta),
            TimerControl::AddDynamic {
                offset_sec,
                title,
                detail,
                cat,
            } => self.add_dynamic_timer(offset_sec, title, detail, cat),
            TimerControl::UpdatePrefs(new_prefs) => self.prefs = new_prefs,
        }
    }

    // Evaluates 60s, custom warning, and spawn thresholds on the worker thread and emits due audio cues.
    fn dispatch_due_cues(&mut self, audio_tx: &Sender<AudioCommand>) {
        if !self.running {
            return;
        }

        let triggers: Vec<(usize, u8, CueType)> = self
            .events
            .iter()
            .filter(|ev| self.prefs.enabled_categories.contains(&ev.category))
            .flat_map(|ev| {
                let remaining = ev.time_sec - self.match_time_sec;
                let mut due = Vec::new();
                if self.prefs.enable_60s_beep
                    && self.prefs.custom_warn_sec < 55.0
                    && remaining <= 60.0
                {
                    due.push((ev.id, 1, CueType::PreWarn60));
                }
                if remaining <= self.prefs.custom_warn_sec {
                    due.push((ev.id, 2, CueType::PreWarn30));
                }
                if self.prefs.enable_spawn_beep && remaining <= 0.0 {
                    due.push((ev.id, 3, CueType::Spawn));
                }
                due
            })
            .collect();

        for (event_id, stage, cue) in triggers {
            if self.fired_cues.insert((event_id, stage)) {
                let _ = audio_tx.send(AudioCommand {
                    cue,
                    volume: self.prefs.volume,
                });
            }
        }
    }

    // Builds a lightweight snapshot for the UI thread to render clocks, timeline markers, and event cards.
    fn snapshot(&self) -> TimerSnapshot {
        TimerSnapshot {
            running: self.running,
            match_time_sec: self.match_time_sec,
            mid_boss_kills: self.mid_boss_kills,
            events: self.events.clone(),
        }
    }
}

// Spawns a worker thread that advances the clock, dispatches cues, and wakes egui reliably while running.
fn spawn_timer_worker(
    ctx: egui::Context,
    start_immediately: bool,
    initial_prefs: SavedPrefs,
    audio_tx: Sender<AudioCommand>,
    shutdown: Arc<AtomicBool>,
) -> (Sender<TimerControl>, Receiver<TimerSnapshot>) {
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<TimerControl>();
    let (snap_tx, snap_rx) = mpsc::channel::<TimerSnapshot>();

    thread::spawn(move || {
        let mut state = TimerWorkerState::new(start_immediately, initial_prefs);
        state.sync_match_time(Instant::now());
        let _ = snap_tx.send(state.snapshot());
        ctx.request_repaint();

        while !shutdown.load(Ordering::Relaxed) {
            let mut mutated = false;
            while let Ok(ctrl) = ctrl_rx.try_recv() {
                state.apply_control(ctrl);
                mutated = true;
            }

            let now = Instant::now();
            let prev_time = state.match_time_sec;
            state.sync_match_time(now);
            if state.running && (state.match_time_sec - prev_time) > 0.0 {
                mutated = true;
            }

            state.dispatch_due_cues(&audio_tx);

            if mutated {
                let _ = snap_tx.send(state.snapshot());
                ctx.request_repaint();
            }

            thread::sleep(Duration::from_millis(100));
        }
    });

    (ctrl_tx, snap_rx)
}

// Picks card background, border stroke, and countdown color based on whether an event is due or imminent.
fn event_card_colors(is_now: bool, is_imminent: bool) -> (egui::Color32, egui::Color32, egui::Color32) {
    if is_now {
        let green = egui::Color32::from_rgb(74, 222, 128);
        (egui::Color32::from_rgb(20, 46, 36), green, green)
    } else if is_imminent {
        let amber = egui::Color32::from_rgb(251, 191, 36);
        (egui::Color32::from_rgb(48, 37, 18), amber, amber)
    } else {
        (
            egui::Color32::from_rgb(24, 30, 44),
            egui::Color32::from_rgb(42, 52, 76),
            egui::Color32::from_rgb(226, 232, 240),
        )
    }
}

// Wraps a UI section in a rounded dark card frame with a thin border and consistent padding.
fn section_frame(fill: egui::Color32, stroke: egui::Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, stroke))
        .corner_radius(10.0_f32)
        .inner_margin(12.0)
}

// Maps an event timestamp onto its horizontal pixel position within the rolling timeline window.
fn timeline_x(rect: egui::Rect, t: f32, start_t: f32, window_sec: f32) -> f32 {
    let frac = (t - start_t) / window_sec;
    rect.left() + frac * rect.width()
}

// Configures dark slate colors, rounded corners, and button/item spacing for a persistent side-panel window.
fn apply_modern_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    let bg_base = egui::Color32::from_rgb(15, 19, 28);
    let bg_card = egui::Color32::from_rgb(24, 30, 44);
    let bg_subtle = egui::Color32::from_rgb(33, 41, 60);
    let border = egui::Color32::from_rgb(52, 64, 92);

    visuals.panel_fill = bg_base;
    visuals.window_fill = bg_base;
    visuals.extreme_bg_color = egui::Color32::from_rgb(11, 14, 21);
    visuals.faint_bg_color = bg_card;
    visuals.widgets.noninteractive.bg_fill = bg_card;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, border);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = bg_subtle;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, border);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(44, 55, 80);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(120, 144, 196));
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);

    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(59, 130, 246);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(147, 197, 253));
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);

    visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(59, 130, 246, 80);
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(96, 165, 250));

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 6.0);
    ctx.set_style(style);
}

// Holds UI-side state, worker channels, and the shared shutdown flag for clean exit.
struct DeadlockTimerApp {
    snapshot: TimerSnapshot,
    prefs: SavedPrefs,
    timer_tx: Sender<TimerControl>,
    snapshot_rx: Receiver<TimerSnapshot>,
    prefs_tx: Sender<SavedPrefs>,
    audio_tx: Sender<AudioCommand>,
    shutdown: Arc<AtomicBool>,
}

impl DeadlockTimerApp {
    // Starts worker threads with a shared shutdown flag, then initializes UI state.
    fn new(
        cc: &eframe::CreationContext<'_>,
        start_immediately: bool,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        apply_modern_theme(&cc.egui_ctx);
        let prefs = load_prefs();
        let audio_tx = spawn_audio_thread(Arc::clone(&shutdown));
        let prefs_tx = spawn_prefs_worker();
        let (timer_tx, snapshot_rx) = spawn_timer_worker(
            cc.egui_ctx.clone(),
            start_immediately,
            prefs.clone(),
            audio_tx.clone(),
            Arc::clone(&shutdown),
        );
        spawn_control_listener(timer_tx.clone(), Arc::clone(&shutdown));

        Self {
            snapshot: TimerSnapshot {
                running: start_immediately,
                match_time_sec: 0.0,
                mid_boss_kills: 0,
                events: build_default_schedule(),
            },
            prefs,
            timer_tx,
            snapshot_rx,
            prefs_tx,
            audio_tx,
            shutdown,
        }
    }

    // Consumes the newest timer snapshot published by the background timer worker.
    fn poll_snapshot(&mut self) {
        while let Ok(latest) = self.snapshot_rx.try_recv() {
            self.snapshot = latest;
        }
    }

    // Sends a control command to the background timer worker thread without blocking UI rendering.
    fn send_control(&self, ctrl: TimerControl) {
        let _ = self.timer_tx.send(ctrl);
    }

    // Syncs updated preferences to the timer worker and queues a non-blocking disk write on the prefs worker.
    fn persist_prefs(&self) {
        let _ = self.prefs_tx.send(self.prefs.clone());
        let _ = self.timer_tx.send(TimerControl::UpdatePrefs(self.prefs.clone()));
    }
}

impl Drop for DeadlockTimerApp {
    // Signals background worker threads to stop as soon as the UI app struct is dropped.
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

impl eframe::App for DeadlockTimerApp {
    // Drains latest snapshots, schedules a 250ms fallback repaint while running, and draws the UI.
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_snapshot();
        if self.snapshot.running {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(4.0);

            // Render the top match clock header, start/pause button, fine time nudges, and reset button.
            section_frame(
                egui::Color32::from_rgb(24, 30, 44),
                egui::Color32::from_rgb(52, 64, 92),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("DEADLOCK TIMERS")
                                .size(18.0)
                                .strong()
                                .color(egui::Color32::from_rgb(248, 250, 252)),
                        );
                        ui.label(
                            egui::RichText::new(if self.snapshot.running {
                                "Match clock running"
                            } else {
                                "Paused — sync to match horn"
                            })
                            .size(11.5)
                            .color(if self.snapshot.running {
                                egui::Color32::from_rgb(74, 222, 128)
                            } else {
                                egui::Color32::from_rgb(148, 163, 184)
                            }),
                        );
                    });

                    ui.add_space(20.0);

                    ui.label(
                        egui::RichText::new(format_mm_ss(self.snapshot.match_time_sec))
                            .size(34.0)
                            .strong()
                            .monospace()
                            .color(if self.snapshot.running {
                                egui::Color32::from_rgb(74, 222, 128)
                            } else {
                                egui::Color32::from_rgb(226, 232, 240)
                            }),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Reset").clicked() {
                            self.send_control(TimerControl::Remote(RemoteCommand::Reset));
                        }
                        for delta in [5.0, 1.0, -1.0, -5.0] {
                            let label = if delta > 0.0 {
                                format!("+{}s", delta as i32)
                            } else {
                                format!("{}s", delta as i32)
                            };
                            if ui.button(label).clicked() {
                                self.send_control(TimerControl::AdjustTime(delta));
                            }
                        }

                        let toggle_label = if self.snapshot.running {
                            "⏸ Pause"
                        } else {
                            "▶ Start at Horn"
                        };
                        let toggle_btn = egui::Button::new(
                            egui::RichText::new(toggle_label).strong().size(14.0),
                        )
                        .fill(if self.snapshot.running {
                            egui::Color32::from_rgb(51, 65, 85)
                        } else {
                            egui::Color32::from_rgb(37, 99, 235)
                        });
                        if ui.add(toggle_btn).clicked() {
                            self.send_control(TimerControl::Remote(RemoteCommand::Toggle));
                        }
                    });
                });
            });

            // Render audio cue controls, category filter checkboxes, and one-click kill/clear timer buttons.
            section_frame(
                egui::Color32::from_rgb(20, 25, 37),
                egui::Color32::from_rgb(42, 52, 76),
            )
            .show(ui, |ui| {
                let mut prefs_changed = false;

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Audio Cues")
                            .strong()
                            .color(egui::Color32::from_rgb(203, 213, 225)),
                    );
                    if ui
                        .add(
                            egui::Slider::new(&mut self.prefs.custom_warn_sec, 30.0..=60.0)
                                .step_by(5.0)
                                .suffix("s warn"),
                        )
                        .changed()
                    {
                        prefs_changed = true;
                    }
                    if ui.checkbox(&mut self.prefs.enable_60s_beep, "60s Ping").changed() {
                        prefs_changed = true;
                    }
                    if ui
                        .checkbox(&mut self.prefs.enable_spawn_beep, "Spawn Chime")
                        .changed()
                    {
                        prefs_changed = true;
                    }
                    if ui
                        .add(egui::Slider::new(&mut self.prefs.volume, 0.0..=1.0).text("Vol"))
                        .changed()
                    {
                        prefs_changed = true;
                    }

                    if ui.button("🔊 Test Beep").clicked() {
                        let _ = self.audio_tx.send(AudioCommand {
                            cue: CueType::PreWarn30,
                            volume: self.prefs.volume,
                        });
                    }

                    if ui.button("Reset Prefs").clicked() {
                        self.prefs = SavedPrefs::default();
                        prefs_changed = true;
                    }
                });

                ui.separator();

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Categories")
                            .strong()
                            .color(egui::Color32::from_rgb(203, 213, 225)),
                    );
                    for &cat in Category::all() {
                        let mut active = self.prefs.enabled_categories.contains(&cat);
                        let text = egui::RichText::new(cat.name())
                            .size(12.5)
                            .color(if active {
                                cat.color()
                            } else {
                                egui::Color32::from_rgb(100, 116, 139)
                            });
                        if ui.checkbox(&mut active, text).changed() {
                            if active {
                                self.prefs.enabled_categories.insert(cat);
                            } else {
                                self.prefs.enabled_categories.remove(&cat);
                            }
                            prefs_changed = true;
                        }
                    }
                });

                if prefs_changed {
                    self.persist_prefs();
                }

                ui.separator();

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Log Clear/Kill")
                            .strong()
                            .color(egui::Color32::from_rgb(203, 213, 225)),
                    );

                    // Show the current respawn interval on the Mid Boss button based on prior kills.
                    let mid_respawn = match self.snapshot.mid_boss_kills {
                        0 => 420.0,
                        1 => 360.0,
                        _ => 300.0,
                    };
                    if ui
                        .button(format!(
                            "Mid Boss Killed (+{}:00)",
                            (mid_respawn as u32) / 60
                        ))
                        .clicked()
                    {
                        self.send_control(TimerControl::Remote(RemoteCommand::MidBoss));
                    }

                    let quick_timers = [
                        ("Sinner's (+5:00)", 300.0, "Sinner's Sacrifice Respawn", "Punch machines back up", Category::Jungle),
                        ("T3 Camp (+5:35)", 335.0, "T3 Camp Respawn", "Large neutral camp respawns", Category::Jungle),
                        ("T2 Camp (+4:50)", 290.0, "T2 Camp Respawn", "Medium neutral camp respawns", Category::Jungle),
                        ("Rift Cleared (+7:00)", 420.0, "Next Unstable Rift (~7m)", "Approximate next Rift spawn", Category::UrnRiftMid),
                    ];
                    for (btn_label, offset_sec, title, detail, cat) in quick_timers {
                        if ui.button(btn_label).clicked() {
                            self.send_control(TimerControl::AddDynamic {
                                offset_sec,
                                title: title.to_string(),
                                detail: detail.to_string(),
                                cat,
                            });
                        }
                    }
                });
            });

            // Draw a rolling 10-minute timeline with minute gridlines and staggered dots for nearby events.
            section_frame(
                egui::Color32::from_rgb(20, 25, 37),
                egui::Color32::from_rgb(42, 52, 76),
            )
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new("UPCOMING 10-MINUTE TIMELINE")
                        .size(12.0)
                        .strong()
                        .color(egui::Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(4.0);

                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 56.0),
                    egui::Sense::empty(),
                );
                let painter = ui.painter_at(rect);
                painter.rect_filled(
                    rect,
                    6.0_f32,
                    egui::Color32::from_rgb(12, 16, 24),
                );
                painter.rect_stroke(
                    rect,
                    6.0_f32,
                    egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(38, 48, 70)),
                    egui::StrokeKind::Inside,
                );

                let window_sec = 600.0;
                let start_t = self.snapshot.match_time_sec;
                let end_t = start_t + window_sec;

                let first_min = (start_t / 60.0).ceil() as u32;
                let last_min = (end_t / 60.0).floor() as u32;
                for m in first_min..=last_min {
                    let t = (m * 60) as f32;
                    let x = timeline_x(rect, t, start_t, window_sec);
                    painter.line_segment(
                        [egui::pos2(x, rect.top() + 2.0), egui::pos2(x, rect.bottom() - 2.0)],
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(45, 56, 80)),
                    );
                    painter.text(
                        egui::pos2(x + 4.0, rect.top() + 3.0),
                        egui::Align2::LEFT_TOP,
                        format!("{}:00", m),
                        egui::FontId::monospace(10.5),
                        egui::Color32::from_rgb(148, 163, 184),
                    );
                }

                let baseline_y = rect.center().y + 8.0;
                let mut last_x: Option<f32> = None;
                let mut stagger_toggle = false;

                for ev in &self.snapshot.events {
                    if !self.prefs.enabled_categories.contains(&ev.category) {
                        continue;
                    }
                    if ev.time_sec >= start_t && ev.time_sec <= end_t {
                        let x = timeline_x(rect, ev.time_sec, start_t, window_sec);

                        // Stagger markers vertically above and below the baseline when events sit within 12px.
                        let y_offset = if let Some(px) = last_x {
                            if (x - px).abs() < 12.0 {
                                stagger_toggle = !stagger_toggle;
                                if stagger_toggle { -8.0 } else { 8.0 }
                            } else {
                                stagger_toggle = false;
                                0.0
                            }
                        } else {
                            0.0
                        };
                        last_x = Some(x);

                        let center = egui::pos2(x, baseline_y + y_offset);
                        if y_offset != 0.0 {
                            painter.line_segment(
                                [egui::pos2(x, baseline_y), center],
                                egui::Stroke::new(
                                    1.2_f32,
                                    ev.category.color().linear_multiply(0.6),
                                ),
                            );
                        }
                        painter.circle_filled(center, 6.0, ev.category.color());
                        painter.circle_stroke(
                            center,
                            6.0,
                            egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(12, 16, 24)),
                        );
                    }
                }

                // Draw a bright vertical bar on the left edge to represent the current match time.
                painter.line_segment(
                    [
                        egui::pos2(rect.left() + 1.0, rect.top()),
                        egui::pos2(rect.left() + 1.0, rect.bottom()),
                    ],
                    egui::Stroke::new(3.0_f32, egui::Color32::from_rgb(248, 250, 252)),
                );
            });

            ui.label(
                egui::RichText::new("NEXT UP")
                    .size(12.0)
                    .strong()
                    .color(egui::Color32::from_rgb(148, 163, 184)),
            );

            // Render a scrollable list of active and upcoming event cards capped at 25 rows per frame.
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());

                    let mut shown = 0;
                    for ev in &self.snapshot.events {
                        if !self.prefs.enabled_categories.contains(&ev.category) {
                            continue;
                        }
                        let remaining = ev.time_sec - self.snapshot.match_time_sec;
                        // Drop events that passed more than 5 seconds ago so recently triggered items stay visible briefly.
                        if remaining < -5.0 {
                            continue;
                        }
                        shown += 1;
                        // Limit visible rows to 25 to keep frame rendering fast even with many dynamic timers.
                        if shown > 25 {
                            break;
                        }

                        let is_now = remaining <= 0.0;
                        let is_imminent =
                            remaining > 0.0 && remaining <= self.prefs.custom_warn_sec;
                        let (card_fill, card_stroke, badge_color) =
                            event_card_colors(is_now, is_imminent);

                        egui::Frame::new()
                            .fill(card_fill)
                            .stroke(egui::Stroke::new(1.0_f32, card_stroke))
                            .corner_radius(8.0_f32)
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(&ev.time_label)
                                            .monospace()
                                            .size(13.0)
                                            .color(egui::Color32::from_rgb(148, 163, 184)),
                                    );

                                    let countdown_text = if is_now {
                                        "NOW".to_string()
                                    } else {
                                        format!("in {}", format_mm_ss(remaining))
                                    };

                                    ui.label(
                                        egui::RichText::new(countdown_text)
                                            .monospace()
                                            .strong()
                                            .size(13.0)
                                            .color(badge_color),
                                    );

                                    ui.label(
                                        egui::RichText::new(&ev.title)
                                            .strong()
                                            .size(13.5)
                                            .color(ev.category.color()),
                                    );

                                    ui.label(
                                        egui::RichText::new(&ev.detail)
                                            .size(12.5)
                                            .color(egui::Color32::from_rgb(148, 163, 184)),
                                    );
                                });
                            });
                    }
                });
        });
    }

    // Sets the shared shutdown flag on window exit so background worker threads terminate cleanly.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

// Handles CLI socket commands (`msg <cmd>`) before starting the eframe GUI window with vsync enabled.
fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("msg") {
        let Some(cmd) = args.get(2) else {
            eprintln!("Usage: deadlock_timers msg <command>");
            std::process::exit(1);
        };
        if let Err(err) = send_remote_command(cmd) {
            eprintln!("{err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let start_immediately = args.iter().any(|arg| arg == "--start");
    let shutdown = Arc::new(AtomicBool::new(false));
    let app_shutdown = Arc::clone(&shutdown);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 650.0]),
        //vsync false keeps the application from "Not responding" when focus is lost.
        vsync: false,
        ..Default::default()
    };

    let res = eframe::run_native(
        "Deadlock Timers",
        options,
        Box::new(move |cc| {
            Ok(Box::new(DeadlockTimerApp::new(
                cc,
                start_immediately,
                app_shutdown,
            )))
        }),
    );

    // Ensure the shutdown flag is always set when run_native returns, even on early exit paths.
    shutdown.store(true, Ordering::Relaxed);
    res
}