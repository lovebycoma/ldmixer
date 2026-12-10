//! Console widgets drawn with egui: a fader with built-in meters, a knob,
//! joined toggle buttons, a switch and click-to-edit value readouts.
//!
//! Values are positions in `0.0..=1.0`; the caller maps them to dB. Every
//! widget edits the value it is given and reports whether the user changed
//! it, so the window can follow the device without feedback loops.

use std::f32::consts::PI;

use eframe::egui::{self,
    pos2, vec2, Align2, Color32, CornerRadius, EventFilter, FontId, Id, Key, Mesh, Pos2, Rect, Response, Sense,
    Shape, Stroke, StrokeKind, Ui,
};

use ldmixer::protocol;

/// One em in points: the body text size the layout is designed around.
pub const EM: f32 = 14.0;

pub fn em(x: f32) -> f32 {
    x * EM
}

pub const fn hex(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// All colors of one appearance. The window is dark unless the user picks
/// the light theme; nothing follows the desktop theme.
pub struct Palette {
    /// Header bar and side columns.
    pub window: Color32,
    /// Behind the strips.
    pub view: Color32,
    /// Preference cards in the side columns.
    pub card: Color32,
    /// Strip header band.
    pub head: Color32,
    /// Divider lines.
    pub line: Color32,
    pub text: Color32,
    pub dim_text: Color32,
    /// Button faces.
    pub button: Color32,
    pub button_hover: Color32,
    /// A lit (on) button: face and text.
    pub lit: Color32,
    pub lit_text: Color32,
    /// Fader slot and the knob's unlit arc.
    pub track: Color32,
    pub tick: Color32,
    pub scale_text: Color32,
    pub meter_bg: Color32,
    /// Peak-hold line over the meter well.
    pub peak: Color32,
    /// Selection and focus.
    pub accent: Color32,
}

pub const DARK: Palette = Palette {
    window: hex(0x1d1f24),
    view: hex(0x16181c),
    card: hex(0x262930),
    head: hex(0x1f2227),
    line: hex(0x2c3038),
    text: hex(0xe6e8ec),
    dim_text: hex(0x8b93a3),
    button: hex(0x30343c),
    button_hover: hex(0x3a3f48),
    lit: hex(0xdfe2e8),
    lit_text: hex(0x16181c),
    track: hex(0x0f1218),
    tick: hex(0x5b6474),
    scale_text: hex(0x8b93a3),
    meter_bg: hex(0x0f1116),
    peak: hex(0xdfe4ec),
    accent: hex(0x3584e4),
};

pub const LIGHT: Palette = Palette {
    window: hex(0xebedf0),
    view: hex(0xf6f7f9),
    card: hex(0xffffff),
    head: hex(0xeceef2),
    line: hex(0xd3d7de),
    text: hex(0x1f2329),
    dim_text: hex(0x5d6472),
    button: hex(0xdfe2e7),
    button_hover: hex(0xd2d6dc),
    lit: hex(0x2c3038),
    lit_text: hex(0xf6f7f9),
    track: hex(0xc4c9d2),
    tick: hex(0x9299a6),
    scale_text: hex(0x5d6472),
    meter_bg: hex(0xd3d7de),
    peak: hex(0x3b404a),
    accent: hex(0x1c71d8),
};

pub fn palette(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode { &DARK } else { &LIGHT }
}

/// State colors: fixed in both appearances.
pub const CUT: Color32 = hex(0xdc2626);
pub const DIM: Color32 = hex(0xf59e0b);
pub const TALK: Color32 = hex(0x22c55e);
pub const ON_STATE_TEXT: Color32 = hex(0x111111);

const METER_LOW: Color32 = hex(0x22c55e);
const METER_MID: Color32 = hex(0xeab308);
const METER_HIGH: Color32 = hex(0xef4444);
/// Fader cap: a dark gray block like a console fader, in both themes.
const CAP: Color32 = hex(0xdfe4ec);
const CAP_TOP: Color32 = hex(0x5a5f69);
const CAP_MID: Color32 = hex(0x40444c);
const CAP_BOTTOM: Color32 = hex(0x2c2f35);
const KNOB_TOP: Color32 = hex(0x40454f);
const KNOB_BOTTOM: Color32 = hex(0x21242b);

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()), mix(a.a(), b.a()))
}

/// A vertical gradient over `rect`, `stops` as (fraction from the top, color).
fn vgradient(rect: Rect, stops: &[(f32, Color32)]) -> Shape {
    let mut mesh = Mesh::default();
    for w in stops.windows(2) {
        let (f0, c0) = w[0];
        let (f1, c1) = w[1];
        let (y0, y1) = (rect.top() + f0 * rect.height(), rect.top() + f1 * rect.height());
        if y1 <= y0 {
            continue;
        }
        let i = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(rect.left(), y0), c0);
        mesh.colored_vertex(pos2(rect.right(), y0), c0);
        mesh.colored_vertex(pos2(rect.left(), y1), c1);
        mesh.colored_vertex(pos2(rect.right(), y1), c1);
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i + 1, i + 3, i + 2);
    }
    Shape::mesh(mesh)
}

/// Keep the arrow keys for a focused widget instead of focus navigation.
fn keep_arrows(ui: &Ui, id: Id) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() },
        )
    });
}

/// Vertical scroll over a hovered control, taken from the surrounding
/// scroll area so the page does not move while a value changes.
fn take_scroll(ui: &Ui) -> f32 {
    ui.input_mut(|i| {
        let d = i.smooth_scroll_delta.y;
        i.smooth_scroll_delta.y = 0.0;
        d
    })
}

/// Pixels of wheel scroll per notch, roughly (egui's line height).
const NOTCH: f32 = 50.0;

/// Where a drag started: the value and the pointer.
#[derive(Clone, Copy)]
struct DragStart {
    value: f64,
    at: Pos2,
}

// ---------------------------------------------------------------------------
// Fader
// ---------------------------------------------------------------------------

// Fader geometry in em, left to right: meters, scale labels, slot with cap.
fn cap_w() -> f32 {
    em(2.0).round()
}
fn cap_h() -> f32 {
    em(2.4).round()
}
fn fader_pad() -> f32 {
    (cap_h() / 2.0 + em(0.1)).round()
}
fn meter_w() -> f32 {
    em(1.2).round()
}
fn meter_gap() -> f32 {
    em(0.25).round()
}
fn label_w() -> f32 {
    em(1.0)
}
/// Gap between the groups (meters, labels, slot).
fn group_gap() -> f32 {
    em(0.4).round()
}
/// Width of the slot the cap runs in.
fn slot_w() -> f32 {
    em(0.27).round().max(2.0)
}
const SCALE_DB: [f32; 8] = [0.0, -6.0, -12.0, -18.0, -24.0, -36.0, -48.0, -60.0];

/// Width of the meters + scale + slot group.
pub fn fader_group_width(channels: usize) -> f32 {
    let n = channels as f32;
    let meters = if channels > 0 { n * meter_w() + (n - 1.0) * meter_gap() + group_gap() } else { 0.0 };
    meters + label_w() + group_gap() + cap_w()
}

/// `(first meter x, right edge of the scale labels, slot center)`, with
/// the group centered in `rect`.
fn fader_layout(rect: Rect, channels: usize) -> (f32, f32, f32) {
    let x0 = (rect.left() + ((rect.width() - fader_group_width(channels)) / 2.0).max(2.0)).round();
    let n = channels as f32;
    let meters = if channels > 0 { n * meter_w() + (n - 1.0) * meter_gap() + group_gap() } else { 0.0 };
    let labels_right = x0 + meters + label_w();
    let slot_x = (labels_right + group_gap() + cap_w() / 2.0).round();
    (x0, labels_right, slot_x)
}

/// Horizontal center of a fader's slot within `rect`, so a readout above
/// it can line up.
pub fn fader_slot_x(rect: Rect, channels: usize) -> f32 {
    fader_layout(rect, channels).2
}

/// Smoothed meter levels and peak holds of one fader, 0..1 on the fader's
/// own dB scale.
#[derive(Clone, Default)]
pub struct Meter {
    pub level: Vec<f32>,
    pub peak: Vec<(f32, std::time::Instant)>,
}

impl Meter {
    pub fn new(channels: usize) -> Meter {
        Meter { level: vec![0.0; channels], peak: vec![(0.0, std::time::Instant::now()); channels] }
    }

    /// Take new readings; true when something visible changed.
    pub fn feed(&mut self, levels: &[f32]) -> bool {
        let now = std::time::Instant::now();
        let mut changed = false;
        for (i, slot) in self.level.iter_mut().enumerate() {
            let v = levels.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            // Fast attack, gentle release, so the bar does not flicker.
            let mut next = if v > *slot { v } else { (*slot * 0.82).max(v) };
            if next < 0.002 {
                next = 0.0;
            }
            changed |= (next - *slot).abs() > 0.001;
            *slot = next;
            let p = &mut self.peak[i];
            if v >= p.0 || now.duration_since(p.1) > std::time::Duration::from_millis(1500) {
                changed |= (p.0 - v).abs() > 0.001;
                *p = (v, now);
            }
        }
        changed
    }

    pub fn clear(&mut self) {
        let n = self.level.len();
        *self = Meter::new(n);
    }
}

/// A vertical fader filling `rect`, with one meter per channel left of the
/// slot. Returns true when the user moved it.
pub fn fader(ui: &mut Ui, rect: Rect, id: Id, value: &mut f64, meter: &Meter, accent: Color32) -> (Response, bool) {
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    let pad = fader_pad();
    let len = (rect.height() - 2.0 * pad).max(1.0);
    let ypos = |p: f64| rect.top() + pad + (1.0 - p as f32) * len;
    let old = *value;

    // Clicking the slot away from the cap jumps there; grabbing the cap
    // keeps its position, so it never leaps under the pointer.
    let pressed = resp.hovered() && ui.input(|i| i.pointer.primary_pressed());
    if pressed {
        resp.request_focus();
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            if (p.y - ypos(*value)).abs() > cap_h() * 0.5 {
                *value = (1.0 - (p.y - rect.top() - pad) / len) as f64;
            }
            ui.data_mut(|d| d.insert_temp(id, DragStart { value: value.clamp(0.0, 1.0), at: p }));
        }
    }
    if resp.is_pointer_button_down_on() && !pressed {
        if let (Some(start), Some(p)) =
            (ui.data(|d| d.get_temp::<DragStart>(id)), ui.input(|i| i.pointer.latest_pos()))
        {
            let fine = ui.input(|i| i.modifiers.shift);
            let scale = if fine { 0.2 } else { 1.0 };
            *value = start.value - ((p.y - start.at.y) * scale / len) as f64;
        }
    }
    if resp.double_clicked() {
        *value = 1.0;
    }
    if resp.hovered() {
        let d = take_scroll(ui);
        if d != 0.0 {
            *value += (d / NOTCH * 0.015) as f64;
        }
    }
    if resp.has_focus() {
        keep_arrows(ui, id);
        let step = ui.input(|i| {
            [(Key::ArrowUp, 0.01), (Key::ArrowDown, -0.01), (Key::PageUp, 0.1), (Key::PageDown, -0.1), (Key::Home, 1.0), (Key::End, -1.0)]
                .iter()
                .filter(|(k, _)| i.key_pressed(*k))
                .map(|(_, s)| *s)
                .sum::<f64>()
        });
        *value += step;
    }
    *value = value.clamp(0.0, 1.0);
    let changed = (*value - old).abs() > f64::EPSILON;

    if !ui.is_rect_visible(rect) {
        return (resp, changed);
    }
    let pal = palette(ui);
    let painter = ui.painter_at(rect.expand(2.0));
    let channels = meter.level.len();
    let (meter_x0, labels_right, slot_x) = fader_layout(rect, channels);
    let top = rect.top() + pad;
    let bottom = top + len;

    // Meter wells and levels: one gradient over the full height, cut at the
    // lit part, so the colors stay tied to the dB scale.
    for i in 0..channels {
        let x = meter_x0 + i as f32 * (meter_w() + meter_gap());
        let well = Rect::from_min_max(pos2(x, top), pos2(x + meter_w(), bottom));
        painter.rect_filled(well, CornerRadius::same(2), pal.meter_bg);
        let m = meter.level[i];
        if m > 0.002 {
            // Stops from the top: red at full scale, green from 70 % down.
            let lit = Rect::from_min_max(pos2(x, bottom - m * len), pos2(x + meter_w(), bottom));
            // Stops as fractions of the full well from its top, moved into
            // the lit rect (which starts at 1 - m).
            let stops: Vec<(f32, Color32)> =
                [(0.0, METER_HIGH), (0.14, METER_MID), (0.3, METER_LOW), (1.0, METER_LOW)]
                    .iter()
                    .map(|&(f, c)| ((f - (1.0 - m)) / m, c))
                    .collect();
            // Clip the stops to the lit rect.
            let mut clipped: Vec<(f32, Color32)> = Vec::new();
            for w in stops.windows(2) {
                let ((t0, c0), (t1, c1)) = (w[0], w[1]);
                if t1 <= 0.0 || t0 >= 1.0 || t1 <= t0 {
                    continue;
                }
                let at = |t: f32| lerp_color(c0, c1, (t - t0) / (t1 - t0));
                let (a, b) = (t0.max(0.0), t1.min(1.0));
                if clipped.last().is_none_or(|l| l.0 < a) {
                    clipped.push((a, at(a)));
                }
                clipped.push((b, at(b)));
            }
            painter.add(vgradient(lit, &clipped));
        }
        let p = meter.peak[i].0;
        if p > 0.01 {
            let y = (bottom - p * len).round();
            let c = if p > 0.95 { METER_HIGH } else { pal.peak };
            painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(meter_w(), 1.0)), 0, c);
        }
    }

    // Scale.
    let font = FontId::proportional(em(0.62));
    for db in SCALE_DB {
        let y = (top + (1.0 - protocol::db_to_fader(Some(db)) as f32) * len).round() + 0.5;
        painter.hline(
            (labels_right + group_gap() * 0.33)..=(labels_right + group_gap() * 0.83),
            y,
            Stroke::new(1.0, pal.tick),
        );
        painter.text(pos2(labels_right, y), Align2::RIGHT_CENTER, format!("{}", db.abs() as i32), font.clone(), pal.scale_text);
    }

    // Slot, filled below the cap in the mix's color.
    let sw = slot_w();
    let slot = Rect::from_min_max(pos2(slot_x - sw / 2.0, top - sw), pos2(slot_x + sw / 2.0, bottom + sw));
    painter.rect_filled(slot, CornerRadius::same((sw / 2.0) as u8), pal.track);
    let cy = ypos(*value);
    let fill = Rect::from_min_max(pos2(slot.left(), cy), slot.max);
    painter.rect_filled(fill, CornerRadius::same((sw / 2.0) as u8), accent.gamma_multiply(0.85));

    // Cap: shadow, body, accent line.
    let cap = Rect::from_center_size(pos2(slot_x, cy), vec2(cap_w(), cap_h()));
    let r = em(0.27);
    let shadow = em(0.14).round();
    painter.rect_filled(cap.translate(vec2(0.0, shadow)), r, Color32::from_black_alpha(115));
    let ru = r as u8;
    let half = cap.height() / 2.0;
    painter.rect_filled(
        Rect::from_min_size(cap.min, vec2(cap.width(), half)),
        CornerRadius { nw: ru, ne: ru, sw: 0, se: 0 },
        CAP_TOP,
    );
    painter.rect_filled(
        Rect::from_min_max(pos2(cap.left(), cap.top() + half), cap.max),
        CornerRadius { nw: 0, ne: 0, sw: ru, se: ru },
        CAP_BOTTOM,
    );
    painter.add(vgradient(
        Rect::from_min_max(pos2(cap.left(), cap.top() + r), pos2(cap.right(), cap.bottom() - r)),
        &[(0.0, CAP_TOP), (0.5, CAP_MID), (1.0, CAP_BOTTOM)],
    ));
    let inset = em(0.27).round();
    painter.rect_filled(
        Rect::from_min_max(pos2(cap.left() + inset, cy - 1.0), pos2(cap.right() - inset, cy + 1.0)),
        0,
        accent,
    );
    if resp.has_focus() {
        painter.rect_stroke(cap.expand(1.5), r + 1.5, Stroke::new(1.0, accent.gamma_multiply(0.6)), StrokeKind::Middle);
    }
    (resp, changed)
}

// ---------------------------------------------------------------------------
// Knob
// ---------------------------------------------------------------------------

const ARC_START: f32 = 0.75 * PI;
const ARC_SWEEP: f32 = 1.5 * PI;

fn arc_points(c: Pos2, r: f32, a0: f32, a1: f32) -> Vec<Pos2> {
    let n = (((a1 - a0).abs() * r / 3.0).ceil() as usize).clamp(2, 128);
    (0..=n)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / n as f32;
            c + vec2(a.cos(), a.sin()) * r
        })
        .collect()
}

/// A stroked arc with round ends.
fn arc(painter: &egui::Painter, c: Pos2, r: f32, a0: f32, a1: f32, width: f32, color: Color32) {
    let pts = arc_points(c, r, a0, a1);
    if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
        painter.circle_filled(first, width / 2.0, color);
        painter.circle_filled(last, width / 2.0, color);
    }
    painter.add(Shape::line(pts, Stroke::new(width, color)));
}

/// A rotary control of `size` points. Bipolar knobs (pan) fill from the
/// center. Returns true when the user turned it.
pub fn knob(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    size: f32,
    bipolar: bool,
    default: f64,
    value: &mut f64,
    accent: Color32,
) -> (Response, bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let id = ui.make_persistent_id(id_salt);
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    let old = *value;

    let pressed = resp.hovered() && ui.input(|i| i.pointer.primary_pressed());
    if pressed {
        resp.request_focus();
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            ui.data_mut(|d| d.insert_temp(id, DragStart { value: *value, at: p }));
        }
    }
    if resp.is_pointer_button_down_on() && !pressed {
        if let (Some(start), Some(p)) =
            (ui.data(|d| d.get_temp::<DragStart>(id)), ui.input(|i| i.pointer.latest_pos()))
        {
            let fine = ui.input(|i| i.modifiers.shift);
            let travel = if fine { em(60.0) } else { em(12.0) };
            let d = p - start.at;
            *value = start.value + ((d.x - d.y) / travel) as f64;
        }
    }
    if resp.double_clicked() {
        *value = default;
    }
    if resp.hovered() {
        let d = take_scroll(ui);
        if d != 0.0 {
            *value += (d / NOTCH * 0.02) as f64;
        }
    }
    if resp.has_focus() {
        keep_arrows(ui, id);
        let step = ui.input(|i| {
            let up = i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::ArrowRight);
            let down = i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowLeft);
            (up as i32 - down as i32) as f64 * 0.01
        });
        *value += step;
    }
    *value = value.clamp(0.0, 1.0);
    let changed = (*value - old).abs() > f64::EPSILON;

    if !ui.is_rect_visible(rect) {
        return (resp, changed);
    }
    let pal = palette(ui);
    let painter = ui.painter_at(rect.expand(1.0));
    let c = rect.center();
    let outer = rect.width().min(rect.height()) / 2.0 - 1.0;
    // Tick ring outside the arc, like a hardware knob's scale.
    let tick = (outer * 0.13).max(2.0);
    let r = outer - tick - (outer * 0.06).max(1.5);
    let ring = (r * 0.16).clamp(2.5, 7.0);
    let angle = |p: f32| ARC_START + p * ARC_SWEEP;
    for i in 0..=10 {
        let a = angle(i as f32 / 10.0);
        let dir = vec2(a.cos(), a.sin());
        painter.line_segment([c + dir * (outer - tick), c + dir * outer], Stroke::new(1.0, pal.tick));
    }
    // End labels below the arc: L / R for pan, -inf / 0 for levels.
    let (left, right) = if bipolar { ("L", "R") } else { ("−∞", "0") };
    let font = FontId::proportional((outer * 0.3).clamp(em(0.55), em(0.75)));
    for (text, a) in [(left, angle(0.0)), (right, angle(1.0))] {
        let p = c + vec2(a.cos(), a.sin()) * outer;
        painter.text(pos2(p.x, p.y.min(rect.bottom() - em(0.75))), Align2::CENTER_TOP, text, font.clone(), pal.scale_text);
    }

    let rr = r - ring / 2.0;
    arc(&painter, c, rr, angle(0.0), angle(1.0), ring, pal.track);
    let v = *value as f32;
    let (a0, a1) = if bipolar {
        let (a, b) = (angle(0.5), angle(v));
        if a < b { (a, b) } else { (b, a) }
    } else {
        (angle(0.0), angle(v))
    };
    if a1 - a0 > 0.001 {
        arc(&painter, c, rr, a0, a1, ring, accent);
    }

    // Body: a vertical gradient, as a triangle fan.
    let body = r - ring - 3.0;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, lerp_color(KNOB_TOP, KNOB_BOTTOM, 0.5));
    let n = 48;
    for i in 0..=n {
        let a = i as f32 / n as f32 * 2.0 * PI;
        let p = c + vec2(a.cos(), a.sin()) * body;
        mesh.colored_vertex(p, lerp_color(KNOB_TOP, KNOB_BOTTOM, (p.y - (c.y - body)) / (2.0 * body)));
        if i > 0 {
            mesh.add_triangle(0, i, i + 1);
        }
    }
    painter.add(Shape::mesh(mesh));

    // Pointer.
    let a = angle(v);
    let dir = vec2(a.cos(), a.sin());
    painter.line_segment(
        [c + dir * body * 0.35, c + dir * body * 0.85],
        Stroke::new((body * 0.12).clamp(1.5, 3.5), CAP),
    );
    if resp.has_focus() {
        painter.circle_stroke(c, r + 1.5, Stroke::new(1.0, accent.gamma_multiply(0.5)));
    }
    (resp, changed)
}

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

/// Small line icons, drawn rather than taken from a font so they look the
/// same with any installed fonts and scale cleanly.
#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Speaker,
    Mic,
    Pencil,
    ChevronRight,
    ChevronDown,
}

/// Draw `icon` centered in a square of side `size` around `c`.
pub fn paint_icon(painter: &egui::Painter, c: Pos2, size: f32, icon: Icon, color: Color32) {
    let s = size / 2.0;
    let w = (size * 0.1).clamp(1.2, 2.2);
    let stroke = Stroke::new(w, color);
    let p = |x: f32, y: f32| c + vec2(x * s, y * s);
    match icon {
        Icon::Speaker => {
            painter.add(Shape::convex_polygon(
                vec![p(-0.9, -0.3), p(-0.45, -0.3), p(0.05, -0.75), p(0.05, 0.75), p(-0.45, 0.3), p(-0.9, 0.3)],
                color,
                Stroke::NONE,
            ));
            for r in [0.45, 0.8] {
                let pts = arc_points(p(0.05, 0.0), r * s, -0.9, 0.9);
                painter.add(Shape::line(pts, stroke));
            }
        }
        Icon::Mic => {
            let body = Rect::from_min_max(p(-0.3, -0.9), p(0.3, 0.25));
            painter.rect_filled(body, 0.3 * s, color);
            let pts = arc_points(p(0.0, -0.05), 0.6 * s, 0.0, PI);
            painter.add(Shape::line(pts, stroke));
            painter.line_segment([p(0.0, 0.55), p(0.0, 0.9)], stroke);
            painter.line_segment([p(-0.35, 0.9), p(0.35, 0.9)], stroke);
        }
        Icon::Pencil => {
            let (a, b) = (p(-0.65, 0.65), p(0.55, -0.55));
            painter.line_segment([a, b], Stroke::new(w * 2.2, color));
            painter.add(Shape::convex_polygon(vec![p(-0.95, 0.95), p(-0.85, 0.45), p(-0.45, 0.85)], color, Stroke::NONE));
            painter.line_segment([p(0.45, -0.85), p(0.85, -0.45)], Stroke::new(w * 1.4, color));
        }
        Icon::ChevronRight => {
            painter.add(Shape::line(vec![p(-0.25, -0.5), p(0.25, 0.0), p(-0.25, 0.5)], stroke));
        }
        Icon::ChevronDown => {
            painter.add(Shape::line(vec![p(-0.5, -0.25), p(0.0, 0.25), p(0.5, -0.25)], stroke));
        }
    }
}

// ---------------------------------------------------------------------------
// Buttons
// ---------------------------------------------------------------------------

/// One button of a joined row.
pub struct Seg<'a> {
    pub label: &'a str,
    /// Drawn instead of the label.
    pub icon: Option<Icon>,
    pub on: bool,
    /// Face and text color when on; `None` = the palette's lit colors.
    pub on_color: Option<(Color32, Color32)>,
    pub enabled: bool,
    pub tooltip: &'a str,
}

impl<'a> Seg<'a> {
    pub fn new(label: &'a str, on: bool, tooltip: &'a str) -> Seg<'a> {
        Seg { label, icon: None, on, on_color: None, enabled: true, tooltip }
    }

    pub fn icon(icon: Icon, on: bool, tooltip: &'a str) -> Seg<'a> {
        Seg { label: "", icon: Some(icon), on, on_color: None, enabled: true, tooltip }
    }

    pub fn color(mut self, face: Color32, text: Color32) -> Self {
        self.on_color = Some((face, text));
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// A row of joined toggle buttons sharing the available width. Returns the
/// index of the button clicked, if any.
pub fn seg_row(ui: &mut Ui, height: f32, font: FontId, segs: &[Seg]) -> Option<usize> {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, height), Sense::hover());
    let pal = palette(ui);
    let n = segs.len().max(1);
    let r = em(0.35) as u8;
    let mut clicked = None;
    for (i, s) in segs.iter().enumerate() {
        let x0 = rect.left() + rect.width() * i as f32 / n as f32;
        let x1 = rect.left() + rect.width() * (i + 1) as f32 / n as f32;
        let br = Rect::from_min_max(pos2(x0.round(), rect.top()), pos2(x1.round(), rect.bottom()));
        let sense = if s.enabled { Sense::click() } else { Sense::hover() };
        let resp = ui.interact(br, ui.scope_id().with(("seg", rect.min.x as i32, rect.min.y as i32, i)), sense);
        let resp = if s.tooltip.is_empty() { resp } else { resp.on_hover_text(s.tooltip) };
        if resp.clicked() {
            clicked = Some(i);
        }
        let corners = CornerRadius {
            nw: if i == 0 { r } else { 0 },
            sw: if i == 0 { r } else { 0 },
            ne: if i + 1 == n { r } else { 0 },
            se: if i + 1 == n { r } else { 0 },
        };
        let (mut face, mut text) = if s.on {
            s.on_color.unwrap_or((pal.lit, pal.lit_text))
        } else if resp.hovered() && s.enabled {
            (pal.button_hover, pal.text)
        } else {
            (pal.button, pal.text)
        };
        if !s.enabled {
            face = face.gamma_multiply(0.5);
            text = pal.dim_text.gamma_multiply(0.6);
        }
        let painter = ui.painter();
        painter.rect_filled(br, corners, face);
        if i > 0 {
            painter.vline(br.left(), br.y_range(), Stroke::new(1.0, pal.window));
        }
        match s.icon {
            Some(icon) => paint_icon(painter, br.center(), (br.height() * 0.5).min(br.width() * 0.6), icon, text),
            None => {
                painter.text(br.center(), Align2::CENTER_CENTER, s.label, font.clone(), text);
            }
        }
    }
    clicked
}

/// An on/off switch. Returns true when flipped.
pub fn switch(ui: &mut Ui, on: &mut bool, enabled: bool) -> Response {
    let size = vec2(em(2.6), em(1.45));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, mut resp) = ui.allocate_exact_size(size, sense);
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let pal = palette(ui);
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let mut track = lerp_color(pal.button_hover, pal.accent, t);
    let mut knob_c = Color32::WHITE;
    if !enabled {
        track = track.gamma_multiply(0.5);
        knob_c = knob_c.gamma_multiply(0.6);
    }
    let radius = rect.height() / 2.0;
    ui.painter().rect_filled(rect, radius, track);
    let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
    ui.painter().circle_filled(pos2(x, rect.center().y), radius - 2.5, knob_c);
    resp
}

// ---------------------------------------------------------------------------
// Value readouts
// ---------------------------------------------------------------------------

/// The readout being typed into: which one, its text, and whether it still
/// needs keyboard focus.
pub type Editing = Option<(Id, String, bool)>;

/// A value readout that turns into a text field when clicked. Returns the
/// typed text when the user presses Enter or clicks away; Escape cancels.
pub fn value_edit(
    ui: &mut Ui,
    editing: &mut Editing,
    id: Id,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
    tooltip: &str,
) -> Option<String> {
    if let Some((eid, buf, focus)) = editing.as_mut().filter(|e| e.0 == id) {
        let _ = eid;
        let resp = ui.add(
            egui::TextEdit::singleline(buf)
                .id(id.with("edit"))
                .font(font)
                .desired_width(width)
                .align(egui::Align2::CENTER_CENTER)
                .margin(vec2(2.0, 0.0)),
        );
        if *focus {
            resp.request_focus();
            *focus = false;
            return None;
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            *editing = None;
            return None;
        }
        if resp.lost_focus() || !resp.has_focus() {
            let typed = buf.clone();
            *editing = None;
            return Some(typed);
        }
        return None;
    }
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, color);
    let (rect, resp) = ui.allocate_exact_size(vec2(width.max(galley.size().x), galley.size().y), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::Text).on_hover_text(tooltip);
    if resp.hovered() {
        let pal = palette(ui);
        ui.painter().rect_filled(rect.expand(1.0), em(0.25), pal.button.gamma_multiply(0.6));
    }
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    if resp.clicked() {
        *editing = Some((id, text.to_string(), true));
    }
    None
}
