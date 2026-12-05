use eframe::egui;
use rodio::{
    OutputStream, Sink,
    source::{SineWave, Source},
};
use std::collections::HashSet;
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

// Event categories used for color-coding, filtering, and audio cue gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Category {
    Jungle,
    Powerups,
    Objectives,
    UrnRiftMid,
    Troopers,
}

impl Category {
    fn all() -> &'static [Category] {
        &[
            Category::Jungle,
            Category::Powerups,
            Category::Objectives,
            Category::UrnRiftMid,
            Category::Troopers,
        ]
    }

    fn key(&self) -> &'static str {
        match self {
            Category::Jungle => "cat_jungle",
            Category::Powerups => "cat_powerups",
            Category::Objectives => "cat_objectives",
            Category::UrnRiftMid => "cat_urn_rift_mid",
            Category::Troopers => "cat_troopers",
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Category::Jungle => "Jungle & Sinners",
            Category::Powerups => "Bridge & Statues",
            Category::Objectives => "Guardians & Walkers",
            Category::UrnRiftMid => "Urn, Rift & Mid Boss",
            Category::Troopers => "Trooper Cadence",
        }
    }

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

#[derive(Debug, Clone)]
struct SavedPrefs {
    enabled_categories: HashSet<Category>,
    enable_60s_beep: bool,
    enable_spawn_beep: bool,
    custom_warn_sec: f32,
    volume: f32,
}

impl Default for SavedPrefs {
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

fn socket_file_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    runtime_dir.join("deadlock_timers.sock")
}

fn spawn_control_listener(ctx: egui::Context) -> Receiver<RemoteCommand> {
    let (tx, rx) = mpsc::channel::<RemoteCommand>();
    thread::spawn(move || {
        let sock_path = socket_file_path();
        let _ = fs::remove_file(&sock_path);

        let Ok(socket) = UnixDatagram::bind(&sock_path) else {
            eprintln!(
                "Warning: Could not bind Unix control socket at {}.",
                sock_path.display()
            );
            return;
        };

        let mut buf = [0_u8; 64];
        while let Ok((len, _)) = socket.recv_from(&mut buf) {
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
                let _ = tx.send(remote_cmd);
                ctx.request_repaint();
            }
        }
    });
    rx
}

fn config_file_path() -> PathBuf {
    let base_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));

    base_dir.join("deadlock_timers").join("prefs.txt")
}

fn parse_bool_flag(val: &str) -> Option<bool> {
    match val {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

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

fn save_prefs(prefs: &SavedPrefs) {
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

// Formats seconds into MM:SS for clocks, countdowns, and pre-formatted labels.
fn format_mm_ss(sec: f32) -> String {
    let total = sec.max(0.0).floor() as u32;
    format!("{:02}:{:02}", total / 60, total % 60)
}

#[derive(Debug, Clone)]
struct GameEvent {
    id: usize,
    time_sec: f32,
    time_label: String, // Pre-formatted to avoid allocating a String every frame
    title: String,
    detail: String,
    category: Category,
}

impl GameEvent {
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

#[derive(Debug, Clone, Copy)]
enum CueType {
    PreWarn60,
    PreWarn30,
    Spawn,
}

struct AudioCommand {
    cue: CueType,
    volume: f32,
}

fn make_tone(freq: f32, ms: u64, gain: f32) -> impl Source<Item = f32> {
    SineWave::new(freq)
        .take_duration(Duration::from_millis(ms))
        .amplify(gain)
}

// Runs rodio on a dedicated worker thread so audio playback never stalls UI frames.
fn spawn_audio_thread() -> Sender<AudioCommand> {
    let (tx, rx) = mpsc::channel::<AudioCommand>();
    thread::spawn(move || {
        let Ok((_stream, stream_handle)) = OutputStream::try_default() else {
            eprintln!("Warning: Could not initialize audio output device.");
            return;
        };

        while let Ok(cmd) = rx.recv() {
            if let Ok(sink) = Sink::try_new(&stream_handle) {
                sink.set_volume(cmd.volume);
                match cmd.cue {
                    CueType::PreWarn60 => {
                        sink.append(make_tone(523.25, 140, 0.25));
                    }
                    CueType::PreWarn30 => {
                        // Use a non-zero carrier with 0.0 gain for the gap; SineWave::new(0.0) panics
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
    });
    tx
}

// Builds the static match schedule and repeating clock events through 60 minutes.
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

    // One-time match milestones and scaling thresholds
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

    // Repeating 5-minute bridge powerup spawns up to 60:00
    for m in (5..=60).step_by(5) {
        add(
            m,
            0,
            "Bridge Powerups",
            "Buffs spawn on side bridges (2:40 duration)",
            Category::Powerups,
        );
    }

    // Repeating 5-minute Soul Urn spawns starting at 10:00 up to 60:00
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

    events.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
    events
}

// Returns (card_fill, card_stroke, countdown_badge_color) based on urgency.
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

fn section_frame(fill: egui::Color32, stroke: egui::Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, stroke))
        .corner_radius(10.0_f32)
        .inner_margin(12.0)
}

fn timeline_x(rect: egui::Rect, t: f32, start_t: f32, window_sec: f32) -> f32 {
    let frac = (t - start_t) / window_sec;
    rect.left() + frac * rect.width()
}

// Applies a dark slate palette, borders, and spacing suited for a second-monitor tile.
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

struct DeadlockTimerApp {
    running: bool,
    match_time_sec: f32,
    last_tick: Instant,
    events: Vec<GameEvent>,
    next_dynamic_id: usize,
    prefs: SavedPrefs,
    fired_cues: HashSet<(usize, u8)>, // Tracks (event_id, stage) so each cue plays once
    audio_tx: Sender<AudioCommand>,
    control_rx: Receiver<RemoteCommand>,
    mid_boss_kills: u32,
}

impl DeadlockTimerApp {
    fn new(cc: &eframe::CreationContext<'_>, start_immediately: bool) -> Self {
        apply_modern_theme(&cc.egui_ctx);

        Self {
            running: start_immediately,
            match_time_sec: 0.0,
            last_tick: Instant::now(),
            events: build_default_schedule(),
            next_dynamic_id: 10_000,
            prefs: load_prefs(),
            fired_cues: HashSet::new(),
            audio_tx: spawn_audio_thread(),
            control_rx: spawn_control_listener(cc.egui_ctx.clone()),
            mid_boss_kills: 0,
        }
    }

    fn start_clock(&mut self) {
        self.last_tick = Instant::now();
        self.running = true;
    }

    fn reset_match(&mut self) {
        self.running = false;
        self.last_tick = Instant::now();
        self.match_time_sec = 0.0;
        self.fired_cues.clear();
        self.mid_boss_kills = 0;
        self.events = build_default_schedule();
    }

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

    fn apply_remote_command(&mut self, cmd: RemoteCommand) {
        match cmd {
            RemoteCommand::Start => self.start_clock(),
            RemoteCommand::Pause => self.running = false,
            RemoteCommand::Toggle => {
                if self.running {
                    self.running = false;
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
        }
    }

    fn poll_remote_commands(&mut self, ctx: &egui::Context) {
        let mut received = false;
        while let Ok(cmd) = self.control_rx.try_recv() {
            self.apply_remote_command(cmd);
            received = true;
        }
        if received {
            ctx.request_repaint();
        }
    }

    // Nudges match time and re-arms cues for any events moved back into the future.
    fn adjust_time(&mut self, delta: f32) {
        self.match_time_sec = (self.match_time_sec + delta).max(0.0);
        self.fired_cues.retain(|&(id, _stage)| {
            self.events
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.time_sec < self.match_time_sec)
                .unwrap_or(false)
        });
    }

    // Inserts a manual respawn timer relative to the current match clock and re-sorts.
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

    fn emit_cue(&mut self, event_id: usize, stage: u8, cue: CueType) {
        if self.fired_cues.insert((event_id, stage)) {
            let _ = self.audio_tx.send(AudioCommand {
                cue,
                volume: self.prefs.volume,
            });
        }
    }

    // Uses one-sided thresholds while fired_cues guarantees each stage triggers at most once.
    fn check_audio_alerts(&mut self) {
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
            self.emit_cue(event_id, stage, cue);
        }
    }
}

impl eframe::App for DeadlockTimerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_remote_commands(ctx);

        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.25);
        self.last_tick = now;

        if self.running {
            self.match_time_sec += dt;
            self.check_audio_alerts();
            // 10 FPS (~100ms) balances responsive clock/timeline updates with low CPU/GPU overhead
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(4.0);

            // Top bar: match clock, play/pause toggle, time nudges, and reset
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
                            egui::RichText::new(if self.running {
                                "Match clock running"
                            } else {
                                "Paused — sync to match horn"
                            })
                            .size(11.5)
                            .color(if self.running {
                                egui::Color32::from_rgb(74, 222, 128)
                            } else {
                                egui::Color32::from_rgb(148, 163, 184)
                            }),
                        );
                    });

                    ui.add_space(20.0);

                    ui.label(
                        egui::RichText::new(format_mm_ss(self.match_time_sec))
                            .size(34.0)
                            .strong()
                            .monospace()
                            .color(if self.running {
                                egui::Color32::from_rgb(74, 222, 128)
                            } else {
                                egui::Color32::from_rgb(226, 232, 240)
                            }),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Reset").clicked() {
                            self.reset_match();
                        }
                        for delta in [5.0, 1.0, -1.0, -5.0] {
                            let label = if delta > 0.0 {
                                format!("+{}s", delta as i32)
                            } else {
                                format!("{}s", delta as i32)
                            };
                            if ui.button(label).clicked() {
                                self.adjust_time(delta);
                            }
                        }

                        let toggle_label = if self.running {
                            "⏸ Pause"
                        } else {
                            "▶ Start at Horn"
                        };
                        let toggle_btn = egui::Button::new(
                            egui::RichText::new(toggle_label).strong().size(14.0),
                        )
                        .fill(if self.running {
                            egui::Color32::from_rgb(51, 65, 85)
                        } else {
                            egui::Color32::from_rgb(37, 99, 235)
                        });
                        if ui.add(toggle_btn).clicked() {
                            if self.running {
                                self.running = false;
                            } else {
                                self.start_clock();
                            }
                        }
                    });
                });
            });

            // Controls card: audio cue settings, category filters, and manual respawn buttons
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
                    save_prefs(&self.prefs);
                }

                ui.separator();

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Log Clear/Kill")
                            .strong()
                            .color(egui::Color32::from_rgb(203, 213, 225)),
                    );

                    // Mid Boss respawn scales down after consecutive kills
                    let mid_respawn = match self.mid_boss_kills {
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
                        self.log_mid_boss_kill();
                    }

                    let quick_timers = [
                        ("Sinner's (+5:00)", 300.0, "Sinner's Sacrifice Respawn", "Punch machines back up", Category::Jungle),
                        ("T3 Camp (+5:35)", 335.0, "T3 Camp Respawn", "Large neutral camp respawns", Category::Jungle),
                        ("T2 Camp (+4:50)", 290.0, "T2 Camp Respawn", "Medium neutral camp respawns", Category::Jungle),
                        ("Rift Cleared (+7:00)", 420.0, "Next Unstable Rift (~7m)", "Approximate next Rift spawn", Category::UrnRiftMid),
                    ];
                    for (btn_label, offset, title, detail, cat) in quick_timers {
                        if ui.button(btn_label).clicked() {
                            self.add_dynamic_timer(offset, title, detail, cat);
                        }
                    }
                });
            });

            // Rolling 10-minute timeline with staggered dots for simultaneous/close timers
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
                let start_t = self.match_time_sec;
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

                for ev in &self.events {
                    if !self.prefs.enabled_categories.contains(&ev.category) {
                        continue;
                    }
                    if ev.time_sec >= start_t && ev.time_sec <= end_t {
                        let x = timeline_x(rect, ev.time_sec, start_t, window_sec);

                        // Alternate above and below when dots are close/overlapping horizontally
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

                // Left edge marks "now" (start_t)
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

            // Full-width scrollable feed with scrollbar pinned to the right edge
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());

                    let mut shown = 0;
                    for ev in &self.events {
                        if !self.prefs.enabled_categories.contains(&ev.category) {
                            continue;
                        }
                        let remaining = ev.time_sec - self.match_time_sec;
                        if remaining < -5.0 {
                            continue;
                        }
                        shown += 1;
                        // Cap visible cards to keep redraws fast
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
}

fn main() -> eframe::Result<()> {
    let start_immediately = std::env::args().any(|arg| arg == "--start");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 650.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Deadlock Timers",
        options,
        Box::new(move |cc| Ok(Box::new(DeadlockTimerApp::new(cc, start_immediately)))),
    )
}