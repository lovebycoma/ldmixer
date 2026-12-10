//! The lD Mixer window (`ldmixer gui`), drawn with egui.
//!
//! Layout follows the official iD Mixer: channel strips in the middle, a
//! Mixes column (Main / Cue A / Cue B as an accordion; the open mix is the
//! one the strips edit, with its master as a knob), and a column with the
//! monitor section, output routing (including loopback) and system
//! settings.
//!
//! The window draws everything itself, in its own dark (default) or light
//! theme, so it looks the same whatever the desktop's GTK or Qt theme is.
//!
//! The window is a client of the lD Mixer daemon (started on demand): it
//! edits a copy of the [`MixerState`], sends it to the daemon, and reflects
//! the daemon's notices. The title bar is the window manager's; the window
//! title shows the device. Closing the window leaves the daemon, and with it
//! the mix and the virtual devices, running.

mod widgets;

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontFamily, FontId, Id, Key, KeyboardShortcut, Layout, Modifiers,
    Rect, RichText, Sense, Stroke, UiBuilder,
};

use ldmixer::config::{self, Settings};
use ldmixer::engine::{MonitorState, SystemState};
use ldmixer::ipc::{self, DeviceSummary, MonitorCmd, Notice, Request};
use ldmixer::mixer::{MixerState, Strip};
use ldmixer::protocol::{self, monitor, Bus, NodeKind, Profile, RouteSource};
use ldmixer::vdev;

use widgets::{em, hex, palette, Editing, Meter, Seg};

pub use ldmixer::APP_ID;

fn bus_name(bus: Bus) -> &'static str {
    match bus {
        Bus::Main => "main",
        Bus::CueA => "cuea",
        Bus::CueB => "cueb",
    }
}

fn bus_from_name(name: &str) -> Option<Bus> {
    Bus::ALL.into_iter().find(|b| bus_name(*b) == name)
}

fn accent(st: &MixerState, bus: Bus) -> Color32 {
    hex(st.mix_color(bus))
}

/// Width of a mono strip; a linked strip is exactly two of them.
fn strip_w() -> f32 {
    em(7.5)
}

/// Width of one side column (Mixes, or Monitor and the rest).
fn column_w() -> f32 {
    em(23.0)
}

/// Height of the strip buttons (Ø, device, S, M).
fn tiny_h() -> f32 {
    em(1.9)
}

/// The bold variant of the UI font (see [`load_fonts`]).
fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

// ---------------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------------

/// Start the GUI. Blocks until the window closes. A second `ldmixer gui`
/// brings the open window forward instead.
pub fn run(mock: bool) -> ExitCode {
    let screenshot = std::env::var_os("LDMIXER_SCREENSHOT").map(PathBuf::from);
    // Development screenshots never hand off to a running window.
    let _lock = if screenshot.is_none() {
        match ipc::try_lock_at(&ipc::gui_lock_path()) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => {
                match ipc::connect_or_spawn(false, mock).and_then(|mut c| c.send(&Request::Raise)) {
                    Ok(()) => println!("lD Mixer is already open"),
                    Err(e) => eprintln!("ldmixer: lD Mixer is already open, but raising it failed: {e:#}"),
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                log::warn!("no single-instance lock: {e:#}");
                None
            }
        }
    } else {
        None
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("lD Mixer")
            .with_app_id(APP_ID)
            .with_inner_size([em(116.0), em(53.0)])
            .with_min_inner_size([em(24.0), em(26.0)]),
        // egui's own system font fallback cost several percent of CPU per
        // frame; load_fonts picks the fonts through fontconfig once instead.
        system_font_fallback: false,
        // wgpu (Vulkan, or GLES where there is no Vulkan) took about a
        // third less CPU per frame than eframe's glow backend.
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let result = eframe::run_native(
        "lD Mixer",
        options,
        Box::new(move |cc| {
            load_fonts(&cc.egui_ctx);
            setup_style(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx, mock, screenshot)))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ldmixer: cannot open the window: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Use the system's sans-serif font (regular and bold, as fontconfig picks
/// them) ahead of egui's built-in fonts, so text looks native and has a
/// real bold, plus a fallback for the user's CJK script (see below). Only
/// reads font files; nothing is configured.
fn load_fonts(ctx: &egui::Context) {
    fn fc_match(pattern: &str) -> Option<(PathBuf, u32)> {
        let out = std::process::Command::new("fc-match").args(["-f", "%{file}\n%{index}", pattern]).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        let mut lines = text.lines();
        let file = PathBuf::from(lines.next()?);
        let index = lines.next().and_then(|i| i.trim().parse().ok()).unwrap_or(0);
        let ext = file.extension()?.to_str()?.to_ascii_lowercase();
        matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc").then_some((file, index))
    }
    let load = |pattern: &str| -> Option<egui::FontData> {
        let (file, index) = fc_match(pattern)?;
        let bytes = std::fs::read(&file).ok()?;
        let mut data = egui::FontData::from_owned(bytes);
        data.index = index;
        Some(data)
    };
    let mut fonts = egui::FontDefinitions::default();
    let mut prop: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut bold_family = prop.clone();
    if let Some(regular) = load("sans-serif") {
        fonts.font_data.insert("system".into(), regular.into());
        prop.insert(0, "system".into());
        bold_family.insert(0, "system".into());
    }
    if let Some(b) = load("sans-serif:bold") {
        fonts.font_data.insert("system-bold".into(), b.into());
        bold_family.insert(0, "system-bold".into());
    }
    // Names in the user's own script (Korean, Japanese, Chinese) when the
    // sans-serif font lacks it: fontconfig's pick for that language, after
    // the fonts above, so it only fills in missing characters.
    let lang = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|l| !l.is_empty()))
        .unwrap_or_default();
    let cjk = match lang.get(..2) {
        Some("ko") => Some("ko"),
        Some("ja") => Some("ja"),
        Some("zh") => Some(if lang.contains("TW") || lang.contains("HK") { "zh-tw" } else { "zh-cn" }),
        _ => None,
    };
    if let Some(lang) = cjk {
        let same = fc_match("sans-serif").map(|f| f.0) == fc_match(&format!("sans-serif:lang={lang}")).map(|f| f.0);
        if !same {
            if let Some(f) = load(&format!("sans-serif:lang={lang}")) {
                fonts.font_data.insert("system-cjk".into(), f.into());
                let at = |fam: &Vec<String>| fam.iter().position(|n| n.starts_with("system")).map_or(0, |p| p + 1);
                let (pi, bi) = (at(&prop), at(&bold_family).max(1).min(bold_family.len()));
                prop.insert(pi, "system-cjk".into());
                bold_family.insert(bi, "system-cjk".into());
            }
        }
    }
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(FontFamily::Name("bold".into()), bold_family);
    ctx.set_fonts(fonts);
}

/// Sizes and colors of stock egui widgets (menus, combo boxes, dialogs),
/// for both themes.
fn setup_style(ctx: &egui::Context) {
    use egui::{TextStyle, Theme};
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, regular(em(0.75))),
            (TextStyle::Body, regular(em(1.0))),
            (TextStyle::Button, regular(em(1.0))),
            (TextStyle::Heading, bold(em(1.05))),
            (TextStyle::Monospace, FontId::monospace(em(0.9))),
        ]
        .into();
        s.spacing.item_spacing = vec2(em(0.5), em(0.4));
        s.spacing.button_padding = vec2(em(0.6), em(0.3));
        s.spacing.interact_size.y = em(1.9);
        s.spacing.combo_width = em(9.0);
        s.spacing.menu_margin = egui::Margin::same(6);
        // Debug builds flag rects off the pixel grid, which is normal at
        // fractional scales.
        #[cfg(debug_assertions)]
        {
            s.debug.show_unaligned = false;
        }
    });
    for (theme, pal) in [(Theme::Dark, &widgets::DARK), (Theme::Light, &widgets::LIGHT)] {
        ctx.style_mut_of(theme, |s| {
            let v = &mut s.visuals;
            v.panel_fill = pal.window;
            v.window_fill = pal.card;
            v.extreme_bg_color = pal.view;
            v.faint_bg_color = pal.card;
            v.window_stroke = Stroke::new(1.0, pal.line);
            v.window_corner_radius = egui::CornerRadius::same(10);
            v.menu_corner_radius = egui::CornerRadius::same(8);
            v.selection.bg_fill = pal.accent;
            v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
            v.hyperlink_color = pal.accent;
            v.override_text_color = Some(pal.text);
            for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
                w.corner_radius = egui::CornerRadius::same(6);
            }
            v.widgets.inactive.weak_bg_fill = pal.button;
            v.widgets.inactive.bg_fill = pal.button;
            v.widgets.hovered.weak_bg_fill = pal.button_hover;
            v.widgets.hovered.bg_fill = pal.button_hover;
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.line);
        });
    }
}

// ---------------------------------------------------------------------------
// Daemon connection
// ---------------------------------------------------------------------------

/// Frame interval while meters move (the daemon reads them at ~30 Hz).
const METER_FRAME: Duration = Duration::from_millis(33);

/// What the connection thread hands to the window.
enum Incoming {
    Online(UnixStream),
    Notice(Notice),
    Offline(String),
}

/// Connect to the daemon (starting it if needed), forward its notices, and
/// reconnect if it goes away unexpectedly. Repeated identical meter
/// readings (silence) are dropped so an idle window does not redraw.
fn connection_thread(mock: bool, tx: mpsc::Sender<Incoming>, ctx: egui::Context) {
    let send = |m: Incoming| {
        let ok = tx.send(m).is_ok();
        ctx.request_repaint();
        ok
    };
    loop {
        let conn = match ipc::connect_or_spawn(true, mock) {
            Ok(c) => c,
            Err(e) => {
                if !send(Incoming::Offline(format!("{e:#}"))) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let ipc::Connection { writer, mut reader } = conn;
        if !send(Incoming::Online(writer)) {
            return;
        }
        let mut last_meters: Option<Vec<Option<f32>>> = None;
        let mut quitting = false;
        while let Ok(Some(n)) = ipc::read_line::<Notice>(&mut reader) {
            if let Notice::Meters(m) = &n {
                if last_meters.as_ref() == Some(m) {
                    continue;
                }
                last_meters = Some(m.clone());
            }
            quitting |= matches!(n, Notice::Quitting);
            if let Notice::Meters(_) = n {
                // One frame per reading: egui answers a zero-delay
                // request_repaint() with two frames, any delay with one.
                if tx.send(Incoming::Notice(n)).is_err() {
                    return;
                }
                ctx.request_repaint_after(Duration::from_millis(1));
                continue;
            }
            if !send(Incoming::Notice(n)) {
                return;
            }
        }
        if quitting {
            return; // the window closes with the daemon
        }
        if !send(Incoming::Offline("The lD Mixer background service stopped; restarting it…".into())) {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

enum TextKind {
    RenameMix(Bus),
    RenameChannel(usize),
    SavePreset,
}

enum Dialog {
    Text { kind: TextKind, heading: String, body: String, text: String, accept: &'static str, focus: bool },
    DeletePreset(String),
    Reset,
    Color { bus: Bus, color: Color32 },
}

#[derive(Clone, Copy, PartialEq)]
enum Width {
    /// Both side columns, side by side.
    Wide,
    /// One side column: Mixes above Monitor.
    Medium,
    /// The strips get the window; the side column slides over them.
    Narrow,
}

struct App {
    profile: &'static Profile,
    rx: mpsc::Receiver<Incoming>,
    /// Writer half of the daemon connection.
    conn: Option<UnixStream>,
    state: MixerState,
    bus: Bus,
    settings: Settings,
    device: Option<DeviceSummary>,
    /// Why there is no device (or no daemon), for the banner.
    offline: Option<String>,
    monitor: Option<MonitorState>,
    /// Monitor knob position.
    mon_value: f64,
    /// When the user last moved the monitor knob; device echoes are ignored
    /// for a moment so the knob does not jump back while dragging.
    monitor_touched: Option<Instant>,
    system: Option<SystemState>,
    vdevs: Vec<vdev::Status>,
    /// Meter levels per node, on the fader scale.
    levels: Vec<f32>,
    /// Smoothed meters per strip, keyed by the strip's first node.
    meters: Vec<Meter>,
    toasts: Vec<(String, Instant)>,
    dialog: Option<Dialog>,
    editing: Editing,
    /// The state changed and is not sent yet (sends are coalesced to ~60/s).
    dirty: bool,
    last_sent: Instant,
    sidebar_open: bool,
    /// The Hidden Channels section is open.
    hidden_open: bool,
    presets: Vec<String>,
    theme_light: Option<bool>,
    /// The window title last set.
    title: String,
    screenshot: Option<(PathBuf, Instant)>,
    started: Instant,
}

impl App {
    fn new(ctx: &egui::Context, mock: bool, screenshot: Option<PathBuf>) -> App {
        let profile = &protocol::PROFILES[0];
        let (tx, rx) = mpsc::channel();
        {
            let ctx = ctx.clone();
            std::thread::Builder::new()
                .name("daemon-link".into())
                .spawn(move || connection_thread(mock, tx, ctx))
                .expect("spawn connection thread");
        }
        let delay = std::env::var("LDMIXER_SCREENSHOT_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1800);
        let bus = std::env::var("LDMIXER_SCREENSHOT_BUS").ok().as_deref().and_then(bus_from_name).unwrap_or(Bus::Main);
        let mut app = App {
            profile,
            rx,
            conn: None,
            state: MixerState::default_for(profile),
            bus,
            settings: Settings::default(),
            device: None,
            offline: None,
            monitor: None,
            mon_value: protocol::db_to_fader(Some(-20.0)),
            monitor_touched: None,
            system: None,
            vdevs: Vec::new(),
            levels: vec![0.0; profile.nodes.len()],
            meters: (0..profile.nodes.len()).map(|_| Meter::new(2)).collect(),
            toasts: Vec::new(),
            dialog: None,
            editing: None,
            dirty: false,
            last_sent: Instant::now(),
            sidebar_open: false,
            hidden_open: false,
            presets: config::list_presets(profile),
            theme_light: None,
            title: String::new(),
            screenshot: screenshot.map(|p| (p, Instant::now() + Duration::from_millis(delay))),
            started: Instant::now(),
        };
        app.apply_theme(ctx);
        app
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let light = self.settings.light_theme;
        if self.theme_light != Some(light) {
            self.theme_light = Some(light);
            ctx.set_theme(if light { egui::Theme::Light } else { egui::Theme::Dark });
        }
    }

    fn send(&mut self, req: Request) {
        if let Some(w) = self.conn.as_mut() {
            if ipc::write_line(w, &req).is_err() {
                self.conn = None;
            }
        }
    }

    /// The state changed; it goes to the daemon within ~16 ms.
    fn commit(&mut self) {
        self.dirty = true;
    }

    fn flush_commit(&mut self) {
        if self.dirty {
            self.dirty = false;
            self.last_sent = Instant::now();
            let st = self.state.clone();
            self.send(Request::SetState(Box::new(st)));
        }
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toasts.push((msg.into(), Instant::now()));
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn connected(&self) -> bool {
        self.device.is_some()
    }

    // -- daemon notices -----------------------------------------------------

    fn drain(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Incoming::Online(w) => self.conn = Some(w),
                Incoming::Offline(reason) => {
                    self.conn = None;
                    self.device = None;
                    self.offline = Some(reason);
                    self.levels.iter_mut().for_each(|l| *l = 0.0);
                    self.meters.iter_mut().for_each(Meter::clear);
                }
                Incoming::Notice(n) => self.on_notice(ctx, n),
            }
        }
    }

    fn on_notice(&mut self, ctx: &egui::Context, n: Notice) {
        match n {
            Notice::Welcome { .. } | Notice::RawReply(_) => {}
            Notice::Device(Some(d), _) => {
                self.device = Some(d);
                self.offline = None;
            }
            Notice::Device(None, reason) => {
                self.device = None;
                self.offline = Some(reason.unwrap_or_else(|| "No interface connected".into()));
                self.levels.iter_mut().for_each(|l| *l = 0.0);
                self.meters.iter_mut().for_each(Meter::clear);
            }
            Notice::State(st) => {
                self.state = *st;
                self.dirty = false;
            }
            Notice::Settings(st) => {
                self.settings = st;
                self.apply_theme(ctx);
            }
            Notice::Meters(levels) => {
                // Meters are drawn on the fader's own dB scale.
                for (slot, db) in self.levels.iter_mut().zip(&levels) {
                    *slot = protocol::db_to_fader(*db) as f32;
                }
                for strip in self.state.visible_strips() {
                    let n = if strip.stereo { 2 } else { 1 };
                    let end = (strip.node + n).min(self.levels.len());
                    let m = &mut self.meters[strip.node];
                    if m.level.len() != n {
                        *m = Meter::new(n);
                    }
                    m.feed(self.levels.get(strip.node..end).unwrap_or(&[]));
                }
            }
            Notice::Monitor(m) => {
                let touched = self.monitor_touched.is_some_and(|t| t.elapsed() < Duration::from_millis(600));
                if !touched {
                    self.mon_value = protocol::db_to_fader(m.volume);
                }
                self.monitor = Some(m);
            }
            Notice::System(s) => self.system = Some(s),
            Notice::VirtualDevices(list) => {
                let old = std::mem::replace(&mut self.vdevs, list.clone());
                for st in &list {
                    let was = old.iter().find(|o| o.spec.node_name == st.spec.node_name).and_then(|o| o.error.clone());
                    if let Some(e) = &st.error {
                        if was.as_ref() != Some(e) {
                            self.toast(format!("{}: {e}", st.spec.description));
                        }
                    }
                }
            }
            Notice::Toast(t) => self.toast(t),
            Notice::Quitting => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Notice::Raise => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }

    // -- actions --------------------------------------------------------------

    fn select_bus(&mut self, bus: Bus) {
        self.bus = bus;
    }

    fn set_hidden(&mut self, node: usize, hidden: bool) {
        if let Some(ch) = self.state.channels.get_mut(node) {
            ch.hidden = hidden;
        }
        self.commit();
        if hidden {
            self.toast("Channel hidden; show it again from the main menu");
        }
    }

    fn monitor_cmd(&mut self, cmd: MonitorCmd) {
        // Show the change right away; the device's answer follows.
        if let Some(m) = self.monitor.as_mut() {
            match &cmd {
                MonitorCmd::Bool(sel, on) => match *sel {
                    monitor::DIM => m.dim = *on,
                    monitor::CUT => m.cut = *on,
                    monitor::ALT => m.alt = *on,
                    monitor::TALKBACK => m.talkback = *on,
                    monitor::MONO => m.mono = *on,
                    monitor::POLARITY => m.polarity = *on,
                    _ => {}
                },
                MonitorCmd::Byte(sel, v) => match *sel {
                    monitor::MONO_MODE => m.mono_mode = *v,
                    monitor::TALKBACK_SOURCE => m.talkback_source = *v,
                    _ => {}
                },
                MonitorCmd::Level(sel, db) if *sel == monitor::DIM_LEVEL => m.dim_level = *db,
                MonitorCmd::Level(..) => {}
            }
        }
        self.send(Request::Monitor(cmd));
    }

    fn set_monitor_volume(&mut self, db: Option<f32>) {
        self.monitor_touched = Some(Instant::now());
        self.send(Request::Monitor(MonitorCmd::Level(monitor::VOLUME, db)));
    }

    fn load_preset(&mut self, name: &str) {
        match config::load_preset(self.profile, name) {
            Ok(st) => {
                self.state = st;
                self.commit();
                self.toast(format!("Recalled preset “{name}”"));
            }
            Err(e) => self.toast(format!("Could not load preset: {e}")),
        }
    }

    fn text_dialog(&mut self, kind: TextKind, heading: &str, body: String, text: String, accept: &'static str) {
        self.dialog = Some(Dialog::Text { kind, heading: heading.into(), body, text, accept, focus: true });
    }

    fn rename_channel(&mut self, node: usize) {
        let text = self.state.channels[node].label.clone();
        self.text_dialog(
            TextKind::RenameChannel(node),
            "Rename Channel",
            "Leave empty to restore the default name.".into(),
            text,
            "Rename",
        );
    }

    fn rename_mix(&mut self, bus: Bus) {
        let text = self.state.mix_names[bus.index()].clone();
        self.text_dialog(
            TextKind::RenameMix(bus),
            "Rename Mix",
            format!("New name for {}. Leave empty to restore the default.", ldmixer::mixer::default_mix_name(bus)),
            text,
            "Rename",
        );
    }

    fn save_preset_dialog(&mut self) {
        self.text_dialog(
            TextKind::SavePreset,
            "Save Preset",
            "Stores every mix, link, name and output route.".into(),
            String::new(),
            "Save",
        );
    }

    fn text_accepted(&mut self, kind: TextKind, text: String) {
        match kind {
            TextKind::RenameMix(bus) => {
                self.state.mix_names[bus.index()] = text.trim().to_string();
                self.commit();
            }
            TextKind::RenameChannel(node) => {
                self.state.channels[node].label = text.trim().to_string();
                self.commit();
            }
            TextKind::SavePreset => match config::save_preset(self.profile, &text, &self.state) {
                Ok(name) => {
                    self.presets = config::list_presets(self.profile);
                    self.toast(format!("Saved preset “{name}”"));
                }
                Err(e) => self.toast(format!("Could not save preset: {e}")),
            },
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() {
            return;
        }
        let pressed = |key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, key)));
        for (key, bus) in [(Key::Num1, Bus::Main), (Key::Num2, Bus::CueA), (Key::Num3, Bus::CueB)] {
            if pressed(key) {
                self.select_bus(bus);
            }
        }
        if pressed(Key::S) {
            self.save_preset_dialog();
        }
    }

    // -- window title ---------------------------------------------------------

    /// The title bar belongs to the window manager; the device goes into
    /// the window title.
    fn update_title(&mut self, ctx: &egui::Context) {
        let title = match &self.device {
            Some(d) if d.mock => format!("lD Mixer — {} (mock device)", d.model),
            Some(d) => match &d.serial {
                Some(s) => format!("lD Mixer — {} · {s}", d.model),
                None => format!("lD Mixer — {}", d.model),
            },
            None => "lD Mixer — Not connected".into(),
        };
        if self.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    /// A compact action button for preference rows.
    fn action(ui: &mut egui::Ui, label: &str) -> bool {
        ui.add(egui::Button::new(RichText::new(label).font(regular(em(0.85)))).min_size(vec2(em(4.5), em(1.9)))).clicked()
    }

    /// What used to be the main menu, laid out in the side column:
    /// presets, and the mixer and app actions.
    fn menu_sections(&mut self, ui: &mut egui::Ui) {
        let pal = palette(ui);
        Self::group_title(ui, "Presets");
        Self::card(ui, |ui| {
            Self::row(ui, false, "Save Preset", "Ctrl+S", |ui| {
                if Self::action(ui, "Save…") {
                    self.save_preset_dialog();
                }
            });
            for name in self.presets.clone() {
                Self::row(ui, true, &name, "", |ui| {
                    if Self::action(ui, "Delete") {
                        self.dialog = Some(Dialog::DeletePreset(name.clone()));
                    }
                    if Self::action(ui, "Recall") {
                        self.load_preset(&name);
                    }
                });
            }
            if self.presets.is_empty() {
                ui.label(RichText::new("No saved presets").font(regular(em(0.8))).color(pal.dim_text));
                ui.add_space(em(0.3));
            }
        });
        ui.add_space(em(1.0));

        Self::group_title(ui, "lD Mixer");
        Self::card(ui, |ui| {
            Self::row(ui, false, "Theme", "", |ui| {
                let light = self.settings.light_theme;
                let segs = [Seg::new("Dark", !light, ""), Seg::new("Light", light, "")];
                ui.allocate_ui(vec2(em(8.0), em(1.9)), |ui| {
                    if let Some(i) = widgets::seg_row(ui, em(1.9), regular(em(0.85)), &segs) {
                        let want = i == 1;
                        if want != light {
                            self.settings.light_theme = want;
                            let st = self.settings.clone();
                            self.send(Request::SetSettings(st));
                            self.apply_theme(ui.ctx());
                        }
                    }
                });
            });
            Self::row(ui, true, "Load Mix from Device", "Replaces the mix with what the interface holds", |ui| {
                if Self::action(ui, "Load") {
                    if self.connected() {
                        self.send(Request::ReadBack);
                    } else {
                        self.toast("No device connected");
                    }
                }
            });
            Self::row(ui, true, "Reset Mixer", "Only DAW 1+2 plays, everything else is down", |ui| {
                if Self::action(ui, "Reset…") {
                    self.dialog = Some(Dialog::Reset);
                }
            });
            Self::row(ui, true, "Quit Completely", "Stops the background service and its virtual devices", |ui| {
                if Self::action(ui, "Quit") {
                    // The window closes when the daemon confirms (or right
                    // away when it is not reachable).
                    self.flush_commit();
                    self.send(Request::Shutdown);
                    if self.conn.is_none() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            });
        });
    }

    fn banner(&self) -> Option<(String, Color32)> {
        if let Some(d) = &self.device {
            return d.mock.then(|| ("Mock device: no hardware is being controlled".to_string(), hex(0x3b82f6)));
        }
        self.offline.clone().map(|r| (capitalize(&r), hex(0xb45309)))
    }

    // -- strips ---------------------------------------------------------------------

    fn strips(&mut self, ui: &mut egui::Ui) {
        let strips = self.state.visible_strips();
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            let h = ui.available_height().max(em(30.0));
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for strip in strips {
                    self.strip(ui, strip, h);
                }
            });
        });
    }

    fn strip(&mut self, ui: &mut egui::Ui, strip: Strip, height: f32) {
        let node = strip.node;
        let kind = self.profile.nodes[node].kind;
        let bus = self.bus;
        let acc = accent(&self.state, bus);
        let pal = palette(ui);
        let w = if strip.stereo { 2.0 * strip_w() } else { strip_w() };
        let (rect, bg) = ui.allocate_exact_size(vec2(w, height), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let id = Id::unique(("strip", node));
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0, pal.view);
        painter.vline(rect.right() - 0.5, rect.y_range(), Stroke::new(1.0, pal.line));

        // Header: name and input type, under a line in the open mix's color.
        let head = Rect::from_min_size(rect.min, vec2(w - 1.0, em(3.6)));
        painter.rect_filled(head, 0, pal.head);
        painter.rect_filled(Rect::from_min_size(head.min, vec2(head.width(), em(0.2))), 0, acc);
        painter.hline(head.x_range(), head.bottom() - 0.5, Stroke::new(1.0, pal.line));
        let name = self.state.strip_name(self.profile, strip);
        let head_resp = ui
            .interact(head, id.with("head"), Sense::click())
            .on_hover_text("Double-click to rename; right-click for more");
        let name_galley = painter.layout(name, bold(em(1.05)), pal.text, head.width() - em(0.8));
        let name_galley = if name_galley.rows.len() > 1 {
            // One line, cut with an ellipsis.
            let mut job = egui::text::LayoutJob::simple_singleline(
                self.state.strip_name(self.profile, strip),
                bold(em(1.05)),
                pal.text,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(head.width() - em(0.8));
            painter.layout_job(job)
        } else {
            name_galley
        };
        painter.galley(pos2(head.center().x - name_galley.size().x / 2.0, head.top() + em(0.7)), name_galley, pal.text);
        let sub = match (kind, strip.stereo) {
            (NodeKind::Mic, false) => "Mic / Line",
            (NodeKind::Mic, true) => "Mic / Line St",
            (NodeKind::Digital, false) => "Optical",
            (NodeKind::Digital, true) => "Optical St",
            (NodeKind::Daw, false) => "DAW",
            (NodeKind::Daw, true) => "DAW Stereo",
        };
        painter.text(pos2(head.center().x, head.bottom() - em(0.6)), Align2::CENTER_BOTTOM, sub, regular(em(0.72)), pal.dim_text);
        if head_resp.double_clicked() {
            self.rename_channel(node);
        }
        for r in [&head_resp, &bg] {
            r.context_menu(|ui| {
                if ui.button("Rename…").clicked() {
                    self.rename_channel(node);
                    ui.close();
                }
                if ui.button("Hide").clicked() {
                    self.set_hidden(node, true);
                    ui.close();
                }
            });
        }

        let inner = Rect::from_min_max(
            pos2(rect.left() + em(0.6), head.bottom() + em(0.85)),
            pos2(rect.right() - em(0.6) - 1.0, rect.bottom() - em(1.25)),
        );
        let mut ui = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Center)).id_salt(id));
        ui.spacing_mut().item_spacing = vec2(0.0, em(0.85));
        let small = bold(em(0.72));

        // Polarity and device buttons, joined and filling the strip.
        let phase_inputs = self.profile.phase_inputs as usize;
        let playback = kind.is_playback();
        let mut segs = Vec::new();
        let has_phase = node < phase_inputs;
        if has_phase {
            segs.push(Seg::new("Ø", self.state.channels[node].phase, "Polarity invert"));
        }
        segs.push(Seg::icon(
            if playback { widgets::Icon::Speaker } else { widgets::Icon::Mic },
            self.state.channels[node].virtual_device,
            if playback {
                "Show as its own output (speaker) in other apps while lD Mixer runs"
            } else {
                "Show as its own input (microphone) in other apps while lD Mixer runs"
            },
        ));
        match widgets::seg_row(&mut ui, tiny_h(), small.clone(), &segs) {
            Some(0) if has_phase => {
                let on = !self.state.channels[node].phase;
                self.state.channels[node].phase = on;
                if strip.stereo && node + 1 < phase_inputs {
                    self.state.channels[node + 1].phase = on;
                }
                self.commit();
            }
            Some(_) => {
                let ch = &mut self.state.channels[node];
                ch.virtual_device = !ch.virtual_device;
                self.commit();
            }
            None => {}
        }

        // One pan per channel; a linked pair shows its left and right side by side.
        let channels = if strip.stereo { 2 } else { 1 };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, em(0.3));
            let col_w = ui.available_width() / channels as f32;
            for (k, ch) in (node..node + channels).enumerate() {
                ui.allocate_ui_with_layout(vec2(col_w, em(5.6)), Layout::top_down(Align::Center), |ui| {
                    let mut v = (self.state.send(ch, bus).pan + 1.0) / 2.0;
                    let default = if strip.stereo { k as f64 } else { 0.5 };
                    let tip = match (strip.stereo, k) {
                        (false, _) => "Pan",
                        (true, 0) => "Pan of the left channel",
                        _ => "Pan of the right channel",
                    };
                    let (resp, changed) = widgets::knob(ui, ("pan", ch), em(3.8), true, default, &mut v, acc);
                    resp.on_hover_text(tip);
                    if changed {
                        self.state.send_mut(ch, bus).pan = v * 2.0 - 1.0;
                        self.commit();
                    }
                    let text = pan_text(self.state.send(ch, bus).pan);
                    if let Some(t) = widgets::value_edit(
                        ui,
                        &mut self.editing,
                        Id::unique(("pan-edit", ch)),
                        &text,
                        regular(em(0.75)),
                        pal.dim_text,
                        em(3.0),
                        "Click to type: C, L50, R30 or -100..100",
                    ) {
                        if let Some(p) = parse_pan(&t) {
                            self.state.send_mut(ch, bus).pan = p;
                            self.commit();
                        }
                    }
                });
            }
        });

        // MONO / STEREO badge between two rules; clicking it links or
        // unlinks the pair (an odd channel links with the one before it).
        let pair_start = node & !1;
        let can_link = pair_start + 1 < self.profile.nodes.len();
        let badge_text = if strip.stereo { "STEREO" } else { "MONO" };
        let (row, _) = ui.allocate_exact_size(vec2(inner.width(), em(1.3)), Sense::hover());
        let galley = ui.painter().layout_no_wrap(badge_text.into(), bold(em(0.62)), pal.dim_text);
        let badge = Rect::from_center_size(row.center(), galley.size() + vec2(em(1.1), em(0.3)));
        let badge_resp = ui.interact(badge, id.with("badge"), if can_link { Sense::click() } else { Sense::hover() });
        let badge_resp = badge_resp.on_hover_text(if !can_link {
            ""
        } else if strip.stereo {
            "Unlink into two mono channels"
        } else {
            "Link with its neighbor as a stereo pair"
        });
        let rule = Stroke::new(1.0, pal.line);
        ui.painter().hline(row.left()..=badge.left() - em(0.4), row.center().y, rule);
        ui.painter().hline(badge.right() + em(0.4)..=row.right(), row.center().y, rule);
        if badge_resp.hovered() && can_link {
            ui.painter().rect_filled(badge, em(0.35), pal.button);
        }
        ui.painter().rect_stroke(badge, em(0.35), Stroke::new(1.0, pal.line), egui::StrokeKind::Inside);
        let text_color = if badge_resp.hovered() { pal.text } else { pal.dim_text };
        ui.painter().galley(badge.center() - galley.size() / 2.0, galley, text_color);
        if badge_resp.clicked() {
            self.state.set_linked(pair_start, !strip.stereo);
            self.commit();
        }

        // Solo and mute, joined like the official mixer's S | M.
        let send = self.state.send(node, bus).clone();
        let (s_label, m_label) = if strip.stereo { ("SOLO", "MUTE") } else { ("S", "M") };
        match widgets::seg_row(
            &mut ui,
            tiny_h(),
            small,
            &[Seg::new(s_label, send.solo, "Solo in this mix"), Seg::new(m_label, send.mute, "Mute in this mix")],
        ) {
            Some(0) => {
                self.state.send_mut(node, bus).solo = !send.solo;
                self.commit();
            }
            Some(_) => {
                self.state.send_mut(node, bus).mute = !send.mute;
                self.commit();
            }
            None => {}
        }

        // The level readout sits right above the fader's slot.
        let readout_h = em(1.2);
        let (row, _) = ui.allocate_exact_size(vec2(inner.width(), readout_h), Sense::hover());
        let fader_rect = Rect::from_min_max(pos2(inner.left(), row.bottom() + em(0.85)), inner.max);
        let fader_rect = if fader_rect.height() < em(8.0) {
            Rect::from_min_size(fader_rect.min, vec2(fader_rect.width(), em(8.0)))
        } else {
            fader_rect
        };
        let slot_x = widgets::fader_slot_x(fader_rect, channels);
        let label_rect = Rect::from_center_size(pos2(slot_x, row.center().y), vec2(em(3.4), readout_h));
        let mut label_ui = ui.new_child(UiBuilder::new().max_rect(label_rect).layout(Layout::top_down(Align::Center)));
        let text = protocol::format_db(protocol::fader_to_db(send.fader));
        if let Some(t) = widgets::value_edit(
            &mut label_ui,
            &mut self.editing,
            Id::unique(("db-edit", node)),
            &text,
            regular(em(0.75)),
            pal.dim_text,
            em(3.1),
            "Click to type a level in dB (e.g. -12, -inf)",
        ) {
            if let Some(db) = parse_db(&t) {
                self.state.send_mut(node, bus).fader = protocol::db_to_fader(db);
                self.commit();
            }
        }

        let mut v = send.fader;
        let meter = self.meters[node].clone();
        let meter = if meter.level.len() == channels { meter } else { Meter::new(channels) };
        let (_, changed) = widgets::fader(&mut ui, fader_rect, id.with("fader"), &mut v, &meter, acc);
        if changed {
            self.state.send_mut(node, bus).fader = v;
            self.commit();
        }
    }

    // -- side columns -------------------------------------------------------------

    fn side(&mut self, ui: &mut egui::Ui, width: Width) {
        let inner_w = column_w() - em(2.0);
        let m = egui::Margin::symmetric(em(1.0) as i8, em(1.0) as i8);
        if width == Width::Wide {
            // Two columns, each scrolling on its own.
            let full = ui.available_rect_before_wrap();
            let left = Rect::from_min_size(full.min, vec2(column_w(), full.height()));
            let right = Rect::from_min_max(pos2(left.right() + 1.0, full.top()), full.max);
            ui.painter().vline(left.right() + 0.5, full.y_range(), Stroke::new(1.0, palette(ui).line));
            for (rect, mixes) in [(left, true), (right, false)] {
                let mut col = ui.new_child(
                    UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)).id_salt(("side-col", mixes)),
                );
                col.set_clip_rect(rect.intersect(ui.clip_rect()));
                egui::ScrollArea::vertical().id_salt(("side-scroll", mixes)).auto_shrink([false, false]).show(&mut col, |ui| {
                    egui::Frame::new().inner_margin(m).show(ui, |ui| {
                        ui.set_width(inner_w);
                        if mixes {
                            self.mixes(ui);
                        } else {
                            self.panel(ui);
                        }
                    });
                });
            }
            ui.advance_cursor_after_rect(full);
            return;
        }
        egui::ScrollArea::vertical().id_salt("side-scroll").auto_shrink([false, false]).show(ui, |ui| {
            {
                egui::Frame::new().inner_margin(m).show(ui, |ui| {
                    ui.set_width(inner_w);
                    self.mixes(ui);
                    ui.add_space(em(0.6));
                    ui.separator();
                    ui.add_space(em(0.6));
                    self.panel(ui);
                });
            }
        });
    }

    /// Section heading.
    fn group_title(ui: &mut egui::Ui, title: &str) {
        ui.label(RichText::new(title).font(bold(em(0.95))));
        ui.add_space(em(0.2));
    }

    fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
        let pal = palette(ui);
        egui::Frame::new()
            .fill(pal.card)
            .corner_radius(em(0.7))
            .stroke(Stroke::new(1.0, pal.line))
            .inner_margin(egui::Margin::symmetric(em(0.9) as i8, em(0.4) as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui)
            })
            .inner
    }

    /// One preference row: title and subtitle on the left, a control on the
    /// right. `sep` draws a divider above it.
    fn row(ui: &mut egui::Ui, sep: bool, title: &str, subtitle: &str, control: impl FnOnce(&mut egui::Ui)) {
        let pal = palette(ui);
        if sep {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, pal.line));
        }
        ui.horizontal(|ui| {
            ui.set_min_height(em(2.8));
            let right_w = em(9.5);
            ui.allocate_ui_with_layout(
                vec2((ui.available_width() - right_w).max(em(5.0)), em(2.8)),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = em(0.1);
                    ui.add_space(em(0.35));
                    ui.add(egui::Label::new(RichText::new(title).font(regular(em(0.95)))).wrap());
                    if !subtitle.is_empty() {
                        ui.add(
                            egui::Label::new(RichText::new(subtitle).font(regular(em(0.75))).color(pal.dim_text)).wrap(),
                        );
                    }
                    ui.add_space(em(0.35));
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), control);
        });
    }

    /// A drop-down of `labels`; returns the newly picked index.
    fn combo(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, selected: Option<usize>, labels: &[String], enabled: bool) -> Option<usize> {
        let mut sel = selected;
        let text = selected.and_then(|i| labels.get(i)).cloned().unwrap_or_else(|| "–".into());
        ui.add_enabled_ui(enabled, |ui| {
            egui::ComboBox::from_id_salt(id).selected_text(text).width(em(9.0)).show_ui(ui, |ui| {
                for (i, l) in labels.iter().enumerate() {
                    ui.selectable_value(&mut sel, Some(i), l);
                }
            });
        });
        (sel != selected).then_some(sel).flatten()
    }

    fn mixes(&mut self, ui: &mut egui::Ui) {
        Self::group_title(ui, "Mixes");
        let pal = palette(ui);
        for bus in Bus::ALL {
            let active = self.bus == bus;
            let color = accent(&self.state, bus);
            Self::card(ui, |ui| {
                let w = ui.available_width();
                let (head, head_resp) = ui.allocate_exact_size(vec2(w, em(3.0)), Sense::click());
                // The color dot doubles as the color picker.
                let dot = Rect::from_center_size(pos2(head.left() + em(0.9), head.center().y), vec2(em(1.6), em(1.6)));
                let dot_resp = ui.interact(dot, Id::unique(("mix-dot", bus.index())), Sense::click()).on_hover_text("Change the color of this mix");
                if dot_resp.hovered() {
                    ui.painter().circle_filled(dot.center(), em(0.8), pal.button);
                }
                ui.painter().circle_filled(dot.center(), em(0.38), color);
                let edit = Rect::from_center_size(pos2(head.right() - em(2.6), head.center().y), vec2(em(1.8), em(1.8)));
                let edit_resp = ui.interact(edit, Id::unique(("mix-rename", bus.index())), Sense::click()).on_hover_text("Rename this mix");
                if edit_resp.hovered() {
                    ui.painter().rect_filled(edit, em(0.4), pal.button);
                }
                widgets::paint_icon(ui.painter(), edit.center(), em(0.9), widgets::Icon::Pencil, pal.dim_text);
                widgets::paint_icon(
                    ui.painter(),
                    pos2(head.right() - em(0.7), head.center().y),
                    em(0.9),
                    if active { widgets::Icon::ChevronDown } else { widgets::Icon::ChevronRight },
                    pal.dim_text,
                );
                let x = head.left() + em(2.1);
                ui.painter().text(
                    pos2(x, head.center().y - em(0.1)),
                    Align2::LEFT_BOTTOM,
                    self.state.mix_name(bus),
                    bold(em(0.95)),
                    if active { color } else { pal.text },
                );
                let master = protocol::format_db(protocol::fader_to_db(self.state.masters[bus.index()]));
                ui.painter().text(
                    pos2(x, head.center().y + em(0.15)),
                    Align2::LEFT_TOP,
                    format!("Master {master}"),
                    regular(em(0.75)),
                    pal.dim_text,
                );
                if dot_resp.clicked() {
                    self.dialog = Some(Dialog::Color { bus, color });
                } else if edit_resp.clicked() {
                    self.rename_mix(bus);
                } else if head_resp.clicked() {
                    self.select_bus(bus);
                }
                if !active {
                    return;
                }
                ui.vertical_centered(|ui| {
                    ui.add_space(em(0.6));
                    let mut v = self.state.masters[bus.index()];
                    let (resp, changed) = widgets::knob(ui, ("master", bus.index()), em(8.2), false, 1.0, &mut v, color);
                    resp.on_hover_text("Mix master level");
                    if changed {
                        self.state.masters[bus.index()] = v;
                        self.commit();
                    }
                    if let Some(t) = widgets::value_edit(
                        ui,
                        &mut self.editing,
                        Id::unique(("master-edit", bus.index())),
                        &master,
                        bold(em(1.5)),
                        pal.text,
                        em(6.0),
                        "Click to type a level in dB",
                    ) {
                        if let Some(db) = parse_db(&t) {
                            self.state.masters[bus.index()] = protocol::db_to_fader(db);
                            self.commit();
                        }
                    }
                    ui.label(RichText::new(self.heard_on(bus)).font(regular(em(0.8))).color(pal.dim_text));
                    ui.add_space(em(0.6));
                });
            });
            ui.add_space(em(0.3));
        }
        ui.add_space(em(0.7));
        self.hidden_channels(ui);
    }

    /// Hidden strips, to bring them back; a section that opens and closes.
    fn hidden_channels(&mut self, ui: &mut egui::Ui) {
        let pal = palette(ui);
        let hidden: Vec<(usize, String)> = self
            .state
            .strips()
            .into_iter()
            .filter(|s| self.state.channels[s.node].hidden)
            .map(|s| (s.node, self.state.strip_name(self.profile, s)))
            .collect();
        Self::card(ui, |ui| {
            let w = ui.available_width();
            let (head, resp) = ui.allocate_exact_size(vec2(w, em(2.6)), Sense::click());
            let resp = resp.on_hover_text("Hide a channel from its right-click menu");
            if resp.clicked() {
                self.hidden_open = !self.hidden_open;
            }
            ui.painter().text(
                pos2(head.left(), head.center().y),
                Align2::LEFT_CENTER,
                format!("Hidden Channels ({})", hidden.len()),
                bold(em(0.95)),
                pal.text,
            );
            widgets::paint_icon(
                ui.painter(),
                pos2(head.right() - em(0.7), head.center().y),
                em(0.9),
                if self.hidden_open { widgets::Icon::ChevronDown } else { widgets::Icon::ChevronRight },
                pal.dim_text,
            );
            if !self.hidden_open {
                return;
            }
            if hidden.is_empty() {
                Self::row(ui, true, "None", "Hide a channel from its right-click menu", |_| {});
                return;
            }
            for (node, name) in &hidden {
                Self::row(ui, true, name, "", |ui| {
                    if Self::action(ui, "Show") {
                        self.set_hidden(*node, false);
                    }
                });
            }
            if hidden.len() > 1 {
                Self::row(ui, true, "All Channels", "", |ui| {
                    if Self::action(ui, "Show All") {
                        for (node, _) in &hidden {
                            self.state.channels[*node].hidden = false;
                        }
                        self.commit();
                    }
                });
            }
        });
    }

    /// Where a mix is heard, from the output routing.
    fn heard_on(&self, bus: Bus) -> String {
        let wanted = match bus {
            Bus::Main => &[RouteSource::Main, RouteSource::Alt][..],
            Bus::CueA => &[RouteSource::CueA][..],
            Bus::CueB => &[RouteSource::CueB][..],
        };
        let outs: Vec<&str> = self
            .profile
            .outputs
            .iter()
            .zip(&self.state.routes)
            .filter(|(_, r)| wanted.contains(r))
            .map(|(o, _)| o.name)
            .collect();
        if outs.is_empty() { "Not routed to any output".into() } else { format!("Heard on: {}", outs.join(", ")) }
    }

    fn panel(&mut self, ui: &mut egui::Ui) {
        let pal = palette(ui);
        let profile = self.profile;
        let mon = self.monitor.clone().unwrap_or_default();

        // Monitor section.
        Self::group_title(ui, "Monitor");
        Self::card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(em(0.6));
                let mut v = self.mon_value;
                let (resp, changed) = widgets::knob(ui, "monitor", em(8.75), false, self.mon_value, &mut v, hex(0xe5e7eb));
                resp.on_hover_text("Monitor volume (follows the front-panel knob)");
                if changed {
                    self.mon_value = v;
                    self.set_monitor_volume(protocol::fader_to_db(v));
                }
                let text = if self.monitor.is_some() { protocol::format_db(protocol::fader_to_db(self.mon_value)) } else { "–".into() };
                if let Some(t) = widgets::value_edit(
                    ui,
                    &mut self.editing,
                    Id::unique("monitor-edit"),
                    &text,
                    bold(em(1.6)),
                    pal.text,
                    em(6.0),
                    "Click to type a level in dB",
                ) {
                    if let Some(db) = parse_db(&t) {
                        self.mon_value = protocol::db_to_fader(db);
                        self.set_monitor_volume(db);
                    }
                }
                ui.add_space(em(0.3));
                // Two joined rows, laid out like the official mixer's monitor buttons.
                let font = bold(em(0.85));
                let rows: [[(u8, &str, bool, Option<Color32>, &str, bool); 3]; 2] = [
                    [
                        (monitor::TALKBACK, "TALK", mon.talkback, Some(widgets::TALK), "Talkback into the cue mixes", profile.has_talkback),
                        (monitor::POLARITY, "Ø", mon.polarity, None, "Invert the polarity of one monitor side", true),
                        (monitor::MONO, "MONO", mon.mono, None, "Sum the monitors to mono", true),
                    ],
                    [
                        (monitor::ALT, "ALT", mon.alt, None, "Switch to the alternate speakers", profile.has_alt),
                        (monitor::DIM, "DIM", mon.dim, Some(widgets::DIM), "Dim the monitors by the dim level", true),
                        (monitor::CUT, "CUT", mon.cut, Some(widgets::CUT), "Mute the monitors", true),
                    ],
                ];
                ui.spacing_mut().item_spacing.y = em(0.4);
                for row in rows {
                    let segs: Vec<Seg> = row
                        .iter()
                        .map(|(_, label, on, color, tip, avail)| {
                            let s = Seg::new(label, *on, tip).enabled(*avail && self.monitor.is_some());
                            match color {
                                Some(c) if *c == widgets::CUT => s.color(*c, Color32::WHITE),
                                Some(c) => s.color(*c, widgets::ON_STATE_TEXT),
                                None => s,
                            }
                        })
                        .collect();
                    if let Some(i) = widgets::seg_row(ui, em(2.3), font.clone(), &segs) {
                        let (sel, _, on, ..) = row[i];
                        self.monitor_cmd(MonitorCmd::Bool(sel, !on));
                    }
                }
                ui.add_space(em(0.6));
            });
        });
        ui.add_space(em(0.6));

        let have = self.monitor.is_some();
        Self::card(ui, |ui| {
            let labels: Vec<String> = ["L + R", "Left Only", "Right Only"].map(String::from).to_vec();
            Self::row(ui, false, "Mono Mode", "", |ui| {
                if let Some(i) = Self::combo(ui, "mono-mode", have.then_some(mon.mono_mode.min(2) as usize), &labels, have) {
                    self.monitor_cmd(MonitorCmd::Byte(monitor::MONO_MODE, i as u8));
                }
            });
            let labels: Vec<String> = ["Mic 1", "Mic 2", "Digi 1"].map(String::from).to_vec();
            Self::row(ui, true, "Talkback Source", "", |ui| {
                let cur = have.then_some(mon.talkback_source.saturating_sub(0x10).min(2) as usize);
                if let Some(i) = Self::combo(ui, "talk-source", cur, &labels, have && profile.has_talkback) {
                    self.monitor_cmd(MonitorCmd::Byte(monitor::TALKBACK_SOURCE, 0x10 + i as u8));
                }
            });
            Self::row(ui, true, "Dim Level", "dB", |ui| {
                let mut v = mon.dim_level.unwrap_or(-20.0);
                let r = ui.add_enabled(have, egui::DragValue::new(&mut v).range(-60.0..=0.0).speed(0.2).fixed_decimals(0));
                if r.changed() {
                    self.monitor_cmd(MonitorCmd::Level(monitor::DIM_LEVEL, Some(v.round())));
                }
            });
            Self::row(
                ui,
                true,
                "Restore Volume",
                "Sets the monitor volume back to its last value when the interface connects",
                |ui| {
                    let mut on = self.settings.restore_monitor_volume;
                    if widgets::switch(ui, &mut on, true).changed() {
                        self.settings.restore_monitor_volume = on;
                        let s = self.settings.clone();
                        self.send(Request::SetSettings(s));
                    }
                },
            );
        });
        ui.add_space(em(1.0));

        // Output routing, loopback included.
        Self::group_title(ui, "Outputs");
        Self::card(ui, |ui| {
            for (i, pair) in profile.outputs.iter().enumerate() {
                let labels: Vec<String> = pair.sources.iter().map(|s| self.state.source_label(*s)).collect();
                let cur = self.state.routes.get(i).and_then(|src| pair.sources.iter().position(|s| s == src));
                let sub = if pair.name == "Loopback" && profile.loopback_capture.is_some() {
                    "Recorded back to the computer as inputs 11+12"
                } else {
                    ""
                };
                Self::row(ui, i > 0, pair.name, sub, |ui| {
                    if let Some(k) = Self::combo(ui, ("route", i), cur, &labels, true) {
                        self.state.routes[i] = pair.sources[k];
                        self.commit();
                    }
                });
            }
            let sub = format!("Adds “{} Loopback” as an input for other apps while lD Mixer is open", profile.name);
            Self::row(ui, true, "Loopback as App Input", &sub, |ui| {
                let mut on = self.settings.loopback_source;
                if widgets::switch(ui, &mut on, profile.loopback_capture.is_some()).changed() {
                    self.settings.loopback_source = on;
                    let s = self.settings.clone();
                    self.send(Request::SetSettings(s));
                }
            });
        });
        ui.add_space(em(1.0));

        self.menu_sections(ui);
        ui.add_space(em(1.0));

        // System.
        Self::group_title(ui, "System");
        let sys = self.system.clone().unwrap_or_default();
        Self::card(ui, |ui| {
            let device = match &self.device {
                Some(d) => format!(
                    "{} · firmware {:x}.{:02x}{}",
                    d.model,
                    d.firmware >> 8,
                    d.firmware & 0xff,
                    if d.mock { " · mock" } else { "" }
                ),
                None => "Not connected".into(),
            };
            Self::row(ui, false, "Device", &device, |_| {});
            let rate = match (&self.system, sys.sample_rate) {
                (None, _) => "–".into(),
                (_, Some(r)) => format!("{:.1} kHz{}", r as f64 / 1000.0, if sys.streaming { "" } else { " (idle)" }),
                (_, None) => "No stream running".into(),
            };
            ui.scope(|ui| Self::row(ui, true, "Sample Rate", &rate, |_| {}))
                .response
                .on_hover_text("Set by the sound server; lD Mixer does not change it");
            let quantum = match (&self.system, sys.quantum) {
                (None, _) => "–".into(),
                (_, Some(q)) => {
                    let rate = sys.sample_rate.unwrap_or(48000).max(1) as f64;
                    format!(
                        "{q} samples · {:.1} ms{}",
                        q as f64 * 1000.0 / rate,
                        if sys.quantum_forced { " (forced)" } else { " (default; apps may change it)" }
                    )
                }
                (_, None) => "Unknown".into(),
            };
            ui.scope(|ui| Self::row(ui, true, "Quantum", &quantum, |_| {}))
                .response
                .on_hover_text("PipeWire's buffer size, set by the sound server; lD Mixer does not change it");
            let labels: Vec<String> = ["ADAT", "S/PDIF"].map(String::from).to_vec();
            // Only 0 (ADAT) and 1 (S/PDIF) are known; other values (the
            // iD24's output port has been seen to answer 255) stay unshown.
            for (title, output, cur) in [("Optical In", false, sys.optical_in), ("Optical Out", true, sys.optical_out)] {
                let cur = cur.filter(|m| (0..=1).contains(m)).map(|m| m as usize);
                Self::row(ui, true, title, "", |ui| {
                    if let Some(k) = Self::combo(ui, title, cur, &labels, profile.has_optical && self.connected()) {
                        self.send(Request::Optical { output, mode: k as i32 });
                    }
                });
            }
        });
        ui.add_space(em(1.0));

        Self::group_title(ui, "About");
        Self::card(ui, |ui| self.about(ui));
        ui.add_space(em(0.5));
    }

    fn about(&self, ui: &mut egui::Ui) {
        let pal = palette(ui);
        let small = |t: &str| RichText::new(t).font(regular(em(0.8))).color(pal.dim_text);
        ui.add_space(em(0.5));
        ui.spacing_mut().item_spacing.y = em(0.3);
        ui.label(RichText::new(format!("lD Mixer {}", env!("CARGO_PKG_VERSION"))).font(bold(em(0.95))));
        ui.add(egui::Label::new(small("Unofficial mixer for Audient iD interfaces (lD = Linux iD). Not affiliated with Audient.")).wrap());
        ui.add(
            egui::Label::new(small(
                "Built largely with AI and not reviewed by a person. Use at your own risk, and keep monitor levels low when trying something new.",
            ))
            .wrap(),
        );
        ui.hyperlink_to(RichText::new("github.com/lovebycoma/ldmixer").font(regular(em(0.85))), "https://github.com/lovebycoma/ldmixer");
        ui.add_space(em(0.3));
        ui.label(RichText::new("Protocol research").font(bold(em(0.85))));
        for (name, url) in [
            ("MixiD", "https://github.com/TheOnlyJoey/MixiD"),
            ("BiD", "https://github.com/baakhoff/BiD"),
            ("Monix", "https://github.com/sKuhLight/monix"),
            ("audient-id24-dkms", "https://github.com/Magnetar-OS/audient-id24-dkms"),
        ] {
            ui.hyperlink_to(RichText::new(name).font(regular(em(0.85))), url);
        }
        ui.add_space(em(0.3));
        ui.label(small("© lovebycoma · MIT License"));
        ui.add_space(em(0.5));
    }

    // -- overlays ---------------------------------------------------------------------

    fn toasts(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|(_, t)| t.elapsed() < Duration::from_secs(4));
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        egui::Area::new(Id::unique("toasts"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -em(1.5)))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = em(0.4);
                for (msg, _) in &self.toasts {
                    egui::Frame::new()
                        .fill(hex(0x2b2e35).gamma_multiply(0.97))
                        .corner_radius(em(1.2))
                        .inner_margin(egui::Margin::symmetric(em(1.2) as i8, em(0.6) as i8))
                        .show(ui, |ui| {
                            ui.label(RichText::new(msg).color(hex(0xf1f3f5)));
                        });
                }
            });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut keep = true;
        let modal = egui::Modal::new(Id::unique("dialog")).show(ctx, |ui| {
            ui.set_width(em(22.0));
            ui.spacing_mut().item_spacing.y = em(0.7);
            let buttons = |ui: &mut egui::Ui, accept: &str| -> (bool, bool) {
                let mut res = (false, false);
                ui.add_space(em(0.3));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(egui::Button::new(accept).min_size(vec2(em(6.0), em(2.1)))).clicked() {
                        res.0 = true;
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(em(6.0), em(2.1)))).clicked() {
                        res.1 = true;
                    }
                });
                res
            };
            match &mut dialog {
                Dialog::Text { heading, body, text, accept, focus, .. } => {
                    ui.label(RichText::new(heading.as_str()).font(bold(em(1.2))));
                    ui.label(body.as_str());
                    let r = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
                    if *focus {
                        r.request_focus();
                        *focus = false;
                    }
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let (ok, cancel) = buttons(ui, accept);
                    if ok || enter {
                        return Some(true);
                    }
                    if cancel {
                        return Some(false);
                    }
                }
                Dialog::DeletePreset(name) => {
                    ui.label(RichText::new("Delete Preset?").font(bold(em(1.2))));
                    ui.label(format!("“{name}” will be removed permanently."));
                    let (ok, cancel) = buttons(ui, "Delete");
                    if ok || cancel {
                        return Some(ok);
                    }
                }
                Dialog::Reset => {
                    ui.label(RichText::new("Reset Mixer?").font(bold(em(1.2))));
                    ui.label("All mixes return to the defaults: only DAW 1+2 plays, everything else is down.");
                    let (ok, cancel) = buttons(ui, "Reset");
                    if ok || cancel {
                        return Some(ok);
                    }
                }
                Dialog::Color { bus, color } => {
                    ui.label(RichText::new(format!("{} Color", self.state.mix_name(*bus))).font(bold(em(1.2))));
                    egui::widgets::color_picker::color_picker_color32(ui, color, egui::widgets::color_picker::Alpha::Opaque);
                    let (ok, cancel) = buttons(ui, "Select");
                    if ok || cancel {
                        return Some(ok);
                    }
                }
            }
            None
        });
        let decided = modal.inner.or_else(|| modal.should_close().then_some(false));
        if let Some(ok) = decided {
            keep = false;
            if ok {
                match dialog {
                    Dialog::Text { kind, text, .. } => self.text_accepted(kind, text),
                    Dialog::DeletePreset(name) => match config::delete_preset(self.profile, &name) {
                        Ok(()) => self.presets = config::list_presets(self.profile),
                        Err(e) => self.toast(format!("Could not delete preset: {e}")),
                    },
                    Dialog::Reset => {
                        self.state = MixerState::default_for(self.profile);
                        self.commit();
                    }
                    Dialog::Color { bus, color } => {
                        let rgb = (color.r() as u32) << 16 | (color.g() as u32) << 8 | color.b() as u32;
                        self.state.set_mix_color(bus, rgb);
                        self.commit();
                    }
                }
                return;
            }
        }
        if keep {
            self.dialog = Some(dialog);
        }
    }

    /// Render the window to a PNG and quit (development aid, `LDMIXER_SCREENSHOT`).
    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, at)) = &self.screenshot else { return };
        let now = Instant::now();
        if now < *at {
            ctx.request_repaint_after(*at - now);
            return;
        }
        let path = path.clone();
        self.screenshot = None;
        let c = ctx.clone();
        ctx.request_screenshot(move |img| {
            let [w, h] = img.resolution();
            let bytes: Vec<u8> = img.pixels().iter().flat_map(|p| p.to_array()).collect();
            if let Err(e) = image::save_buffer(&path, &bytes, w as u32, h as u32, image::ColorType::Rgba8) {
                eprintln!("screenshot failed: {e}");
            }
            c.send_viewport_cmd(egui::ViewportCommand::Close);
            c.request_repaint();
        });
        ctx.request_repaint();
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain(ctx);
        if self.dirty {
            let wait = Duration::from_millis(16).saturating_sub(self.last_sent.elapsed());
            if wait.is_zero() {
                self.flush_commit();
            } else {
                ctx.request_repaint_after(wait);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.shortcuts(&ctx);
        self.update_title(&ctx);
        let pal = palette(ui);
        let total = ui.available_width();
        let width = if total >= em(90.0) {
            Width::Wide
        } else if total >= em(55.0) {
            Width::Medium
        } else {
            Width::Narrow
        };
        if width != Width::Narrow {
            self.sidebar_open = false;
        }

        if let Some((text, color)) = self.banner() {
            egui::Panel::top("banner")
                .frame(egui::Frame::new().fill(color).inner_margin(egui::Margin::symmetric(em(0.9) as i8, em(0.45) as i8)))
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add(egui::Label::new(RichText::new(text).color(Color32::WHITE)).wrap());
                    });
                });
        }
        // Strips | side column, split by hand: the rest of the window.
        let rest = ui.available_rect_before_wrap();
        let side_w = match width {
            Width::Wide => 2.0 * column_w() + 1.0,
            Width::Medium => column_w(),
            Width::Narrow => 0.0,
        };
        let strips_rect = Rect::from_min_max(rest.min, pos2(rest.right() - side_w, rest.bottom()));
        if side_w > 0.0 {
            let side_rect = Rect::from_min_max(pos2(strips_rect.right(), rest.top()), rest.max);
            ui.painter().rect_filled(side_rect, 0, pal.window);
            ui.painter().vline(side_rect.left() + 0.5, side_rect.y_range(), Stroke::new(1.0, pal.line));
            let mut side_ui = ui.new_child(UiBuilder::new().max_rect(side_rect).layout(Layout::top_down(Align::Min)).id_salt("side"));
            side_ui.set_clip_rect(side_rect);
            self.side(&mut side_ui, width);
        }
        ui.painter().rect_filled(strips_rect, 0, pal.view);
        let mut strips_ui = ui.new_child(UiBuilder::new().max_rect(strips_rect).layout(Layout::top_down(Align::Min)).id_salt("strips"));
        strips_ui.set_clip_rect(strips_rect);
        self.strips(&mut strips_ui);
        ui.advance_cursor_after_rect(rest);
        if width == Width::Narrow && self.sidebar_open {
            let area = strips_rect;
            egui::Area::new(Id::unique("sidebar"))
                .fixed_pos(pos2(area.right() - column_w(), area.top()))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    egui::Frame::new().fill(pal.window).stroke(Stroke::new(1.0, pal.line)).show(ui, |ui| {
                        ui.set_width(column_w());
                        ui.set_height(area.height());
                        self.side(ui, Width::Narrow);
                    });
                });
        }

        if width == Width::Narrow {
            // With no header, the side column's toggle floats over the
            // strips' top-right corner (and over the column when open).
            egui::Area::new(Id::unique("sidebar-toggle"))
                .fixed_pos(pos2(strips_rect.right() - em(10.5), strips_rect.top() + em(0.5)))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    ui.set_width(em(10.0));
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        let label = if self.sidebar_open { "Close" } else { "Mixes & Monitor" };
                        let r = ui
                            .add(egui::Button::new(RichText::new(label).font(regular(em(0.85)))).fill(pal.button))
                            .on_hover_text("Show or hide the Mixes and Monitor column");
                        if r.clicked() {
                            self.sidebar_open = !self.sidebar_open;
                        }
                    });
                });
        }

        self.toasts(&ctx);
        self.dialogs(&ctx);
        // Keep the meters falling and peak holds expiring between readings.
        if self.meters.iter().any(|m| m.level.iter().any(|l| *l > 0.0) || m.peak.iter().any(|p| p.0 > 0.01)) {
            ctx.request_repaint_after(METER_FRAME * 3);
        }
        if self.started.elapsed() < Duration::from_secs(1) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.screenshot(&ctx);
    }

    fn on_exit(&mut self) {
        // The daemon keeps the mixer running; only the window closes.
        self.flush_commit();
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn pan_text(p: f64) -> String {
    let v = (p * 100.0).round() as i32;
    match v {
        0 => "C".into(),
        v if v < 0 => format!("L{}", -v),
        v => format!("R{v}"),
    }
}

/// Parse a typed level: "-12", "-12 dB", "−6.5", "-inf", "mute", "off".
/// Values above 0 dB are capped at 0 dB. `None` = not understood;
/// `Some(None)` = silence.
fn parse_db(text: &str) -> Option<Option<f32>> {
    let t = text.trim().to_lowercase().replace('−', "-");
    let t = t.trim_end_matches("db").trim();
    if matches!(t, "-inf" | "inf" | "-∞" | "mute" | "off") {
        return Some(None);
    }
    let v: f32 = t.parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    Some(if v <= protocol::FLOOR_DB { None } else { Some(v.min(0.0)) })
}

/// Parse a typed pan: "C", "L", "R", "L30", "R 45", "-100".."100".
fn parse_pan(text: &str) -> Option<f64> {
    let t = text.trim().to_uppercase().replace('−', "-");
    let num = |s: &str| -> Option<f64> {
        let s = s.trim();
        if s.is_empty() { Some(100.0) } else { s.parse::<f64>().ok() }
    };
    let v = if t == "C" || t == "0" {
        0.0
    } else if let Some(rest) = t.strip_prefix('L') {
        -num(rest)?
    } else if let Some(rest) = t.strip_prefix('R') {
        num(rest)?
    } else {
        t.parse::<f64>().ok()?
    };
    Some((v / 100.0).clamp(-1.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_values() {
        assert_eq!(parse_db("-12"), Some(Some(-12.0)));
        assert_eq!(parse_db(" -6.5 dB "), Some(Some(-6.5)));
        assert_eq!(parse_db("+3"), Some(Some(0.0)));
        assert_eq!(parse_db("-inf"), Some(None));
        assert_eq!(parse_db("-200"), Some(None));
        assert_eq!(parse_db("loud"), None);
        assert_eq!(parse_pan("C"), Some(0.0));
        assert_eq!(parse_pan("L30"), Some(-0.3));
        assert_eq!(parse_pan("r"), Some(1.0));
        assert_eq!(parse_pan("-50"), Some(-0.5));
        assert_eq!(parse_pan("x"), None);
    }
}
