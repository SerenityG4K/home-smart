//! Effets visuels : dégradés, lueurs, ombres douces et animations.
//!
//! Les animations ne demandent un redessin que pendant qu'elles jouent :
//! au repos, l'interface ne consomme rien.

use super::theme;
use eframe::egui::epaint::{ClippedShape, Mesh, Shadow};
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Shape, Ui};
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Lueur radiale douce (décroissance quasi gaussienne vers le transparent).
pub fn glow(p: &Painter, center: Pos2, radius: f32, color: Color32) {
    if radius <= 1.0 || color.a() == 0 {
        return;
    }
    let rings = [(0.0, 1.0), (0.35, 0.62), (0.65, 0.25), (1.0, 0.0)];
    let n = 40u32;
    let mut m = Mesh::default();
    for (r, k) in rings {
        for i in 0..n {
            let a = i as f32 / n as f32 * TAU;
            m.colored_vertex(center + vec2(a.cos(), a.sin()) * radius * r, color.gamma_multiply(k));
        }
    }
    for ring in 0..rings.len() as u32 - 1 {
        for i in 0..n {
            let (a, b) = (ring * n + i, ring * n + (i + 1) % n);
            let (c, d) = (a + n, b + n);
            m.add_triangle(a, b, d);
            m.add_triangle(a, d, c);
        }
    }
    p.add(Shape::mesh(m));
}

/// Fond de l'application : uni, avec un halo lagon très discret en haut à droite (thème sombre).
pub fn background(ctx: &egui::Context) {
    let rect = ctx.content_rect();
    let p = ctx.layer_painter(egui::LayerId::background());
    p.rect_filled(rect, 0.0, theme::bg());
    if !theme::is_light() {
        let r = rect.width().max(rect.height());
        glow(&p, pos2(rect.right() - rect.width() * 0.2, rect.top() - r * 0.08), r * 0.5, theme::alpha(theme::accent(), 0.05));
    }
}

/// Ombre portée douce sous un rectangle arrondi.
pub fn shadow(p: &Painter, rect: Rect, radius: u8, lift: f32) {
    let s = Shadow {
        offset: [0, (4.0 + lift * 6.0) as i8],
        blur: (14.0 + lift * 14.0) as u8,
        spread: 0,
        color: Color32::from_black_alpha((90.0 + lift * 50.0) as u8),
    };
    p.add(s.as_shape(rect, CornerRadius::same(radius)));
}

// ---- Animations -----------------------------------------------------------------------

/// Courbe « ease-out » cubique.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Valeur animée vers `target` (interpolation douce, sans redessin au repos).
pub fn tween(ui: &Ui, id: impl std::hash::Hash + std::fmt::Debug, target: f32, secs: f32) -> f32 {
    ui.ctx().animate_value_with_time(Id::unique(id), target, secs)
}

/// Valeur qui rejoint `target` en ralentissant à l'arrivée : une pastille qui glisse, des lignes qui
/// se resserrent. Posée d'emblée au premier appel.
pub fn glide(ctx: &egui::Context, id: Id, target: f32, secs: f32) -> f32 {
    #[derive(Clone, Copy)]
    struct Move {
        from: f32,
        to: f32,
        since: Option<Instant>,
    }
    let mut m = ctx.data(|d| d.get_temp::<Move>(id)).unwrap_or(Move { from: target, to: target, since: None });
    let at = |ctx: &egui::Context, m: &Move| m.since.map_or(m.to, |s| egui::lerp(m.from..=m.to, progress(ctx, s, secs)));
    if m.to != target {
        m = Move { from: at(ctx, &m), to: target, since: Some(Instant::now()) };
    }
    let now = at(ctx, &m);
    if now == m.to {
        m.since = None;
    }
    ctx.data_mut(|d| d.insert_temp(id, m));
    now
}

/// Fenêtres du milieu : depuis quand chacune est ouverte et son dernier dessin, pour l'effacer en
/// douceur quand elle se ferme.
#[derive(Clone, Default)]
struct Windows(Arc<Mutex<HashMap<Id, Window>>>);

struct Window {
    /// Dernière image où elle était là.
    last: u64,
    opened: Instant,
    closed: Option<Instant>,
    drawn: Vec<ClippedShape>,
}

fn windows(ctx: &egui::Context) -> Windows {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Windows>(Id::unique("fenetres")).clone())
}

/// Fenêtre posée au milieu : le voile et la fenêtre arrivent ensemble, en montant légèrement.
pub fn modal<R>(ctx: &egui::Context, name: &'static str, frame: egui::Frame, add: impl FnOnce(&mut Ui) -> R) -> egui::ModalResponse<R> {
    let (id, nr, all) = (Id::unique(name), ctx.cumulative_frame_nr(), windows(ctx));
    // Absente de l'image d'avant : elle vient de s'ouvrir.
    let opened = all.0.lock().unwrap().get(&id).filter(|w| w.last + 1 >= nr).map_or_else(Instant::now, |w| w.opened);
    let t = progress(ctx, opened, 0.2);
    let area = egui::Modal::default_area(id).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, (1.0 - t) * 16.0));
    let r = egui::Modal::new(id).area(area).backdrop_color(theme::scrim().gamma_multiply(t)).frame(frame).show(ctx, add);
    let drawn = ctx.graphics(|g| g.get(r.response.layer_id).map(|l| l.all_entries().cloned().collect())).unwrap_or_default();
    all.0.lock().unwrap().insert(id, Window { last: nr, opened, closed: None, drawn });
    r
}

/// Efface en fondu les fenêtres qui viennent de se fermer. Ce n'est plus qu'un dessin : on peut déjà
/// cliquer dessous. À appeler après toutes les fenêtres.
pub fn farewell(ctx: &egui::Context) {
    let (nr, all) = (ctx.cumulative_frame_nr(), windows(ctx));
    all.0.lock().unwrap().retain(|id, w| {
        if w.last == nr {
            return true;
        }
        let k = 1.0 - progress(ctx, *w.closed.get_or_insert_with(Instant::now), 0.14);
        let mut p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, id.with("depart")));
        p.set_opacity(k);
        for s in &w.drawn {
            p.with_clip_rect(s.clip_rect).add(s.shape.clone());
        }
        k > 0.0
    });
}

/// Panneau de droite, à `t` de sa place (0 : hors de l'écran, 1 : en place) ; le voile suit.
pub fn sheet<R>(ctx: &egui::Context, name: &'static str, t: f32, width: f32, add: impl FnOnce(&mut Ui) -> R) -> egui::ModalResponse<R> {
    let id = Id::unique(name);
    let (screen, t) = (ctx.content_rect(), ease_out(t));
    let width = if screen.width() < 720.0 { screen.width() - 24.0 } else { width };
    let mut frame = egui::Frame::new().fill(theme::surface()).corner_radius(CornerRadius::same(26)).inner_margin(egui::Margin::symmetric(24, 22));
    frame = frame.shadow(Shadow { offset: [-12, 0], blur: 48, spread: 0, color: Color32::from_black_alpha(if theme::is_light() { 40 } else { 120 }) });
    if !theme::is_light() {
        frame = frame.stroke(egui::Stroke::new(1.0, theme::line()));
    }
    // Sans `constrain`, egui le ramènerait dans la fenêtre : il ne glisserait pas.
    let area = egui::Modal::default_area(id).anchor(egui::Align2::RIGHT_TOP, vec2(-12.0 + (1.0 - t) * (width + 40.0), 12.0)).constrain(false).fade_in(false);
    egui::Modal::new(id).area(area).backdrop_color(theme::scrim().gamma_multiply(t)).frame(frame).show(ctx, |ui| {
        ui.set_width(width - 48.0);
        ui.set_max_width(width - 48.0);
        ui.set_height(screen.height() - 24.0 - 44.0);
        add(ui)
    })
}

/// Tuile enfoncée : le rectangle se resserre un peu sous le doigt ou la souris.
pub fn pressed(ui: &Ui, resp: &egui::Response, rect: Rect) -> Rect {
    let k = ui.ctx().animate_bool_with_time(resp.id.with("appui"), resp.is_pointer_button_down_on(), 0.08);
    rect.shrink(2.5 * k)
}

/// Progression 0 → 1 depuis `since`, avec ease-out ; redemande un dessin tant que ce n'est pas fini.
pub fn progress(ctx: &egui::Context, since: Instant, secs: f32) -> f32 {
    let t = since.elapsed().as_secs_f32() / secs;
    if t < 1.0 {
        ctx.request_repaint();
    }
    ease_out(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Une image de 1200 × 800 ; rend ce que `add` y a lu.
    fn frame<R>(ctx: &egui::Context, mut add: impl FnMut(&egui::Context) -> R) -> R {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))), ..Default::default() };
        let mut out = None;
        ctx.run_ui(input, |ui| out = Some(add(ui.ctx()))).textures_delta.clear();
        out.unwrap()
    }

    #[test]
    fn une_pastille_glisse_puis_se_pose() {
        let (ctx, id) = (egui::Context::default(), Id::unique("essai"));
        let at = |target: f32| frame(&ctx, |c| glide(c, id, target, 0.12));
        assert_eq!(at(10.0), 10.0, "posée d'emblée");
        let mut seen = vec![at(50.0)];
        assert!(seen[0] < 30.0, "ne saute pas : {}", seen[0]);
        while seen.last() != Some(&50.0) && seen.len() < 200 {
            std::thread::sleep(Duration::from_millis(5));
            seen.push(at(50.0));
        }
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "jamais en arrière : {seen:?}");
        assert_eq!(seen.last(), Some(&50.0));
        // Changée en route : elle repart d'où elle est.
        at(90.0);
        std::thread::sleep(Duration::from_millis(30));
        let there = at(90.0);
        let back = at(50.0);
        assert!(there > 50.0 && (back - there).abs() < 12.0, "{there} puis {back}");
    }

    #[test]
    fn le_panneau_de_droite_sort_vraiment_de_l_ecran() {
        let ctx = egui::Context::default();
        let left = |t: f32| {
            frame(&ctx, |c| sheet(c, "essai", t, 400.0, |ui| ui.label("x")).response.rect.right());
            frame(&ctx, |c| {
                let mut x = 0.0;
                sheet(c, "essai", t, 400.0, |ui| x = ui.max_rect().left());
                x
            })
        };
        let (out, half, there) = (left(0.0), left(0.5), left(1.0));
        assert!(out > 1200.0, "hors de l'écran : {out}");
        assert!(half < out && half > there, "{out} {half} {there}");
        assert!((there - (1200.0 - 12.0 - 400.0 + 24.0)).abs() < 2.0, "posé à droite : {there}");
    }

    #[test]
    fn une_fenetre_rejoue_son_arrivee_a_chaque_ouverture() {
        let ctx = egui::Context::default();
        let y = || {
            frame(&ctx, |c| {
                let mut y = 0.0;
                modal(c, "essai", egui::Frame::new(), |ui| {
                    ui.set_min_size(vec2(200.0, 100.0));
                    y = ui.max_rect().top();
                });
                y
            })
        };
        let open = |label: &str| {
            y(); // la première image mesure la fenêtre
            let first = y();
            std::thread::sleep(Duration::from_millis(230));
            y();
            let last = y();
            assert!(first > last + 6.0, "{label} : {first} puis {last}");
            last
        };
        let there = open("première fois");
        assert_eq!(y(), there, "au repos");
        frame(&ctx, |_| ());
        open("de nouveau");
    }

    #[test]
    fn une_fenetre_fermee_s_efface_en_fondu() {
        let ctx = egui::Context::default();
        let ghost = egui::LayerId::new(egui::Order::Foreground, Id::unique("essai").with("depart"));
        let left = |open: bool| {
            frame(&ctx, |c| {
                if open {
                    modal(c, "essai", egui::Frame::new(), |ui| ui.label("x"));
                }
                farewell(c);
                c.graphics(|g| g.get(ghost).map_or(0, |l| l.all_entries().count()))
            })
        };
        left(true);
        assert_eq!(left(true), 0, "ouverte : rien de plus");
        assert!(left(false) > 1, "le voile et le texte s'effacent");
        std::thread::sleep(Duration::from_millis(160));
        left(false);
        assert_eq!(left(false), 0, "partie");
    }
}
