//! Graphiques dessinés au pinceau : courbe de puissance et barres de consommation.

use super::theme;
use super::widgets::fr;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Sense, Shape, Stroke, Ui};

const AXIS_FONT: f32 = 11.5;

/// Maximum « rond » de l'axe et nombre de graduations (pas de 1, 2 ou 5 × 10ⁿ).
pub fn nice_axis(v: f64) -> (f64, usize) {
    if v <= 0.0 {
        return (1.0, 4);
    }
    let p = 10f64.powf(v.log10().floor());
    for (m, n) in [(1.0, 5), (2.0, 4), (2.5, 5), (4.0, 4), (5.0, 5), (8.0, 4), (10.0, 5)] {
        if v <= m * p + 1e-9 {
            return (m * p, n);
        }
    }
    (10.0 * p, 5)
}

fn frame(ui: &mut Ui, size: egui::Vec2) -> (Rect, Rect, egui::Response) {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let plot = Rect::from_min_max(rect.min + vec2(44.0, 8.0), rect.max - vec2(8.0, 22.0));
    (rect, plot, resp)
}

fn grid(ui: &Ui, plot: Rect, axis: (f64, usize), unit: &str) {
    let (max, n) = axis;
    let step = max / n as f64;
    let decimals = if step >= 1.0 { 0 } else if step >= 0.1 { 1 } else { 2 };
    let p = ui.painter();
    for i in 0..=n {
        let y = plot.bottom() - plot.height() * i as f32 / n as f32;
        p.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, theme::line().gamma_multiply(if i == 0 { 1.4 } else { 0.7 })));
        let v = step * i as f64;
        let label = format!("{} {unit}", fr(v, decimals));
        p.text(pos2(plot.left() - 6.0, y), Align2::RIGHT_CENTER, label, FontId::proportional(AXIS_FONT), theme::faint());
    }
}

/// Couleurs des deux courbes de débit (réception, envoi) : écart vérifié pour les daltoniens et
/// contraste suffisant, dans les deux thèmes.
pub fn rate_colors() -> (Color32, Color32) {
    if theme::is_light() {
        (Color32::from_rgb(0x00, 0x91, 0x8a), Color32::from_rgb(0xb8, 0x6e, 0x00))
    } else {
        (Color32::from_rgb(0x00, 0xa3, 0x9a), Color32::from_rgb(0xc9, 0x85, 0x00))
    }
}

/// Débit des 10 dernières minutes, en Mbit/s. Un trou dans les mesures (box ou serveur arrêté) reste
/// un trou.
pub fn rate_chart(ui: &mut Ui, samples: &[homesmart::hub::RateSample], width: f32) {
    const SPAN: f64 = 600.0;
    const HOLE: u64 = 75_000;
    let (_, plot, resp) = frame(ui, vec2(width, 190.0));
    let mbit = |b: u64| b as f64 * 8.0 / 1e6;
    let axis = nice_axis(samples.iter().map(|s| mbit(s.down.max(s.up))).fold(0.0, f64::max) * 1.05);
    grid(ui, plot, axis, "");
    let p = ui.painter();
    for (min, label) in [(10, "il y a 10 min"), (5, "5 min"), (0, "maintenant")] {
        let x = plot.right() - plot.width() * min as f32 / 10.0;
        let align = match min {
            10 => Align2::LEFT_TOP,
            0 => Align2::RIGHT_TOP,
            _ => Align2::CENTER_TOP,
        };
        p.text(pos2(x, plot.bottom() + 4.0), align, label, FontId::proportional(AXIS_FONT), theme::faint());
    }
    let Some(last) = samples.last().filter(|_| samples.len() >= 2) else {
        p.text(plot.center(), Align2::CENTER_CENTER, "La courbe se remplit au fil des mesures", FontId::proportional(12.5), theme::faint());
        return;
    };
    let now = chrono::Utc::now().timestamp_millis() as u64;
    // L'horloge du serveur peut différer un peu de celle de ce PC : on se cale sur la dernière mesure.
    let end = if now.abs_diff(last.at) < 60_000 { now.max(last.at) } else { last.at };
    let x_of = |at: u64| plot.right() - plot.width() * (end.saturating_sub(at) as f64 / 1000.0 / SPAN).min(1.0) as f32;
    let y_of = |b: u64| plot.bottom() - plot.height() * (mbit(b) / axis.0) as f32;
    let (down, up) = rate_colors();
    for (color, wash, get) in [(down, true, (|s| s.down) as fn(&homesmart::hub::RateSample) -> u64), (up, false, |s| s.up)] {
        for run in samples.chunk_by(|a, b| b.at.saturating_sub(a.at) < HOLE) {
            let line: Vec<_> = run.iter().filter(|s| end.saturating_sub(s.at) <= 600_000).map(|s| pos2(x_of(s.at), y_of(get(s)))).collect();
            if wash {
                for w in line.windows(2) {
                    let quad = vec![w[0], w[1], pos2(w[1].x, plot.bottom()), pos2(w[0].x, plot.bottom())];
                    p.add(Shape::convex_polygon(quad, color.gamma_multiply(0.10), Stroke::NONE));
                }
            }
            p.add(Shape::line(line, Stroke::new(2.0, color)));
        }
        let c = pos2(x_of(last.at), y_of(get(last)));
        p.circle_filled(c, 6.0, theme::surface());
        p.circle_filled(c, 4.0, color);
    }
    if let Some(pos) = resp.hover_pos().filter(|p| plot.expand(6.0).contains(*p)) {
        let Some(s) = samples.iter().min_by(|a, b| (x_of(a.at) - pos.x).abs().total_cmp(&(x_of(b.at) - pos.x).abs())) else { return };
        let x = x_of(s.at);
        p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, theme::muted().gamma_multiply(0.5)));
        for (b, color) in [(s.down, down), (s.up, up)] {
            p.circle_filled(pos2(x, y_of(b)), 6.0, theme::surface());
            p.circle_filled(pos2(x, y_of(b)), 4.0, color);
        }
        let at = chrono::DateTime::from_timestamp_millis(s.at as i64).map(|t| t.with_timezone(&chrono::Local).format("%H:%M:%S").to_string()).unwrap_or_default();
        resp.on_hover_text_at_pointer(format!("{at}\nRéception : {} Mbit/s\nEnvoi : {} Mbit/s", fr(mbit(s.down), 1), fr(mbit(s.up), 1)));
    }
}

/// Courbe de puissance sur 24 h (une valeur par tranche de 5 min).
pub fn power_curve(ui: &mut Ui, values: &[f32], upto_slot: usize, width: f32, color: Color32) {
    let (_, plot, resp) = frame(ui, vec2(width, 170.0));
    let n = values.len().max(1);
    let shown = &values[..upto_slot.min(values.len())];
    let axis = nice_axis(shown.iter().cloned().fold(0.0f32, f32::max) as f64 * 1.05);
    let max = axis.0;
    grid(ui, plot, axis, "W");
    let p = ui.painter();
    for h in [0, 6, 12, 18, 24] {
        let x = plot.left() + plot.width() * h as f32 / 24.0;
        p.text(pos2(x, plot.bottom() + 4.0), Align2::CENTER_TOP, format!("{h} h"), FontId::proportional(AXIS_FONT), theme::faint());
    }
    let pt = |i: usize, v: f32| pos2(plot.left() + plot.width() * (i as f32 + 0.5) / n as f32, plot.bottom() - plot.height() * (v as f64 / max) as f32);
    if shown.len() >= 2 {
        let line: Vec<_> = shown.iter().enumerate().map(|(i, v)| pt(i, *v)).collect();
        // Remplissage léger sous la courbe, découpé en bandes verticales (forme non convexe).
        for w in line.windows(2) {
            let quad = vec![w[0], w[1], pos2(w[1].x, plot.bottom()), pos2(w[0].x, plot.bottom())];
            p.add(Shape::convex_polygon(quad, color.gamma_multiply(0.14), Stroke::NONE));
        }
        p.add(Shape::line(line, Stroke::new(1.8, color)));
    } else {
        p.text(plot.center(), Align2::CENTER_CENTER, "Pas encore de mesure aujourd'hui", FontId::proportional(12.0), theme::faint());
    }
    if let Some(pos) = resp.hover_pos().filter(|p| plot.contains(*p)) {
        let i = (((pos.x - plot.left()) / plot.width()) * n as f32).floor() as usize;
        if let Some(v) = shown.get(i) {
            let x = pt(i, *v).x;
            p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, theme::muted().gamma_multiply(0.5)));
            p.circle_filled(pt(i, *v), 3.5, color);
            let mins = i * 5;
            resp.on_hover_text_at_pointer(format!("{:02}:{:02}  ·  {} W", mins / 60, mins % 60, fr(*v as f64, 0)));
        }
    }
}
