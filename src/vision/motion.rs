//! Mouvement dans l'image, sans IA : quelques calculs sur une image réduite (160 points de large,
//! en gris), quelques fois par seconde. Léger : une fraction de milliseconde par image.
//!
//! - un **fond** appris en continu (moyenne glissante) ; un point bouge s'il s'en écarte nettement ;
//! - l'image est découpée en cases de 8 × 8 : une case bouge si une bonne part de ses points bouge
//!   (un point isolé, la neige de l'image de nuit, ne fait pas une case) ;
//! - la **zone en mouvement** est le plus grand groupe de cases voisines ; trop petit, il est ignoré ;
//! - presque toute l'image qui change d'un coup (lampe allumée, passage en vision de nuit, caméra
//!   orientée) n'est pas un mouvement : le fond est réappris ;
//! - le mouvement commence après quelques images de suite, et finit après quelques secondes de calme.

use super::geom::BBox;
use crate::camera::Frame;

/// Largeur de l'image réduite (points).
const WIDTH: usize = 160;
/// Côté d'une case (points de l'image réduite).
const CELL: usize = 8;

/// Réglages du détecteur.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionSettings {
    /// Écart de gris (0…255) avec le fond à partir duquel un point bouge.
    pub threshold: f32,
    /// Part des points d'une case qui doivent bouger pour que la case bouge.
    pub cell_share: f32,
    /// Plus petite zone retenue (cases).
    pub min_cells: usize,
    /// Au-delà de cette part de cases qui bougent, c'est toute l'image qui a changé : pas un mouvement.
    pub global: f32,
    /// Vitesse d'apprentissage du fond (part rattrapée à chaque image) ; dix fois plus lente là
    /// où ça bouge, pour qu'une personne arrêtée ne disparaisse pas aussitôt.
    pub learn: f32,
    /// Images de suite avec une zone en mouvement avant de dire « mouvement ».
    pub start_frames: u32,
    /// Secondes sans mouvement avant de dire qu'il est fini.
    pub end_after: f64,
    /// Après une orientation de la caméra : secondes à attendre avant de regarder de nouveau.
    pub settle: f64,
}

impl Default for MotionSettings {
    fn default() -> Self {
        MotionSettings { threshold: 25.0, cell_share: 0.25, min_cells: 3, global: 0.5, learn: 0.05, start_frames: 2, end_after: 3.0, settle: 1.2 }
    }
}

/// Début ou fin d'un mouvement.
#[derive(Clone, Debug, PartialEq)]
pub enum MotionEvent {
    Started { bbox: BBox },
    /// Fini ; `duration` : de la première à la dernière image où ça bougeait (secondes).
    Ended { duration: f64 },
}

#[derive(Default)]
pub struct MotionDetector {
    pub s: MotionSettings,
    size: (usize, usize),
    bg: Vec<f32>,
    ignore_until: f64,
    streak: u32,
    since: Option<f64>,
    last_motion: f64,
    /// Zone en mouvement à la dernière image (coordonnées 0…1).
    pub region: Option<BBox>,
}

/// Image réduite en gris : (largeur, hauteur, points).
fn reduce(frame: &Frame) -> (usize, usize, Vec<f32>) {
    let step = (frame.width / WIDTH).max(1);
    let (w, h) = (frame.width / step, frame.height / step);
    let mut out = vec![0f32; w * h];
    // Un point sur deux de chaque bloc, en ligne et en colonne : assez pour une moyenne.
    let sub = (step / 2).max(1);
    let n = (step.div_ceil(sub) * step.div_ceil(sub)) as f32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0u32;
            for dy in (0..step).step_by(sub) {
                let row = (y * step + dy) * frame.width;
                for dx in (0..step).step_by(sub) {
                    let i = (row + x * step + dx) * 4;
                    let p = &frame.rgba[i..i + 3];
                    sum += (p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8;
                }
            }
            out[y * w + x] = sum as f32 / n;
        }
    }
    (w, h, out)
}

impl MotionDetector {
    pub fn new(s: MotionSettings) -> Self {
        MotionDetector { s, ..MotionDetector::default() }
    }

    /// Mouvement en cours ?
    pub fn active(&self) -> bool {
        self.since.is_some()
    }

    /// La caméra a été orientée : le fond est à réapprendre, et rien n'est jugé pendant `settle`.
    pub fn moved(&mut self, now: f64) {
        self.bg.clear();
        self.ignore_until = now + self.s.settle;
        self.streak = 0;
        self.region = None;
    }

    /// Juge une image (`now` : secondes, horloge du détecteur).
    pub fn update(&mut self, now: f64, frame: &Frame) -> Vec<MotionEvent> {
        let (w, h, g) = reduce(frame);
        let mut events = Vec::new();
        if self.bg.len() != g.len() || self.size != (w, h) || now < self.ignore_until {
            (self.bg, self.size, self.region) = (g, (w, h), None);
            self.streak = 0;
            self.finish(now, &mut events);
            return events;
        }
        let (cw, ch) = (w / CELL, h / CELL);
        let mut moving = vec![false; w * h];
        let mut cells = vec![0u32; cw * ch];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if (g[i] - self.bg[i]).abs() >= self.s.threshold {
                    moving[i] = true;
                    if x / CELL < cw && y / CELL < ch {
                        cells[(y / CELL) * cw + x / CELL] += 1;
                    }
                }
            }
        }
        let need = (self.s.cell_share * (CELL * CELL) as f32).ceil() as u32;
        let active: Vec<bool> = cells.iter().map(|&n| n >= need).collect();
        let n_active = active.iter().filter(|&&a| a).count();
        if n_active as f32 > self.s.global * (cw * ch).max(1) as f32 {
            // Toute l'image a changé : nouveau fond, pas de mouvement.
            (self.bg, self.region) = (g, None);
            self.streak = 0;
            self.finish(now, &mut events);
            return events;
        }
        for i in 0..g.len() {
            let k = if moving[i] { self.s.learn * 0.1 } else { self.s.learn };
            self.bg[i] += k * (g[i] - self.bg[i]);
        }
        self.region = largest_group(&active, cw, ch, self.s.min_cells).map(|(x0, y0, x1, y1)| {
            BBox::new((x0 * CELL) as f32 / w as f32, (y0 * CELL) as f32 / h as f32, ((x1 + 1) * CELL) as f32 / w as f32, ((y1 + 1) * CELL) as f32 / h as f32)
        });
        match self.region {
            Some(bbox) => {
                self.streak += 1;
                self.last_motion = now;
                if self.since.is_none() && self.streak >= self.s.start_frames {
                    self.since = Some(now);
                    events.push(MotionEvent::Started { bbox });
                }
            }
            None => {
                self.streak = 0;
                self.finish(now, &mut events);
            }
        }
        events
    }

    /// Fin du mouvement si le calme dure depuis `end_after`.
    fn finish(&mut self, now: f64, events: &mut Vec<MotionEvent>) {
        if let Some(since) = self.since {
            if now - self.last_motion >= self.s.end_after {
                self.since = None;
                events.push(MotionEvent::Ended { duration: (self.last_motion - since).max(0.0) });
            }
        }
    }
}

/// Plus grand groupe de cases voisines (4-connexité) : ses bornes en cases (x0, y0, x1, y1).
fn largest_group(active: &[bool], cw: usize, ch: usize, min: usize) -> Option<(usize, usize, usize, usize)> {
    let mut seen = vec![false; active.len()];
    let mut best: Option<(usize, (usize, usize, usize, usize))> = None;
    let mut stack = Vec::new();
    for start in 0..active.len() {
        if !active[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut n, mut b) = (0, (cw, ch, 0, 0));
        while let Some(i) = stack.pop() {
            n += 1;
            let (x, y) = (i % cw, i / cw);
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
            let mut push = |j: usize| {
                if active[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 {
                push(i - 1);
            }
            if x + 1 < cw {
                push(i + 1);
            }
            if y > 0 {
                push(i - cw);
            }
            if y + 1 < ch {
                push(i + cw);
            }
        }
        if n >= min && best.is_none_or(|(bn, _)| n > bn) {
            best = Some((n, b));
        }
    }
    best.map(|(_, b)| b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 640;
    const H: usize = 360;

    /// Fond gris texturé, avec éventuellement un carré clair (une « personne ») à `x` (0…1).
    fn frame(square: Option<f32>, light: u8) -> Frame {
        let mut rgba = vec![0u8; W * H * 4];
        for y in 0..H {
            for x in 0..W {
                let base = light.saturating_add(((x / 40 + y / 40) % 2 * 20) as u8);
                let v = match square {
                    Some(sx) if (x as f32) >= sx * W as f32 && (x as f32) < sx * W as f32 + 80.0 && (120..280).contains(&y) => 230,
                    _ => base,
                };
                let i = (y * W + x) * 4;
                rgba[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        Frame { seq: 0, width: W, height: H, rgba }
    }

    #[test]
    fn a_moving_square_is_found_and_ends() {
        let mut d = MotionDetector::new(MotionSettings::default());
        let mut t = 0.0;
        // Fond calme : rien.
        for _ in 0..5 {
            assert!(d.update(t, &frame(None, 60)).is_empty());
            t += 0.2;
        }
        // Un carré qui traverse : mouvement, au bon endroit.
        let mut started = None;
        for k in 0..10 {
            let x = 0.1 + k as f32 * 0.06;
            for e in d.update(t, &frame(Some(x), 60)) {
                if let MotionEvent::Started { bbox } = e {
                    started = Some((x, bbox));
                }
            }
            t += 0.2;
        }
        let (x, bbox) = started.expect("mouvement trouvé");
        assert!(d.active());
        let c = bbox.center();
        assert!((c.y - 0.55).abs() < 0.15, "hauteur de la zone : {bbox:?}");
        assert!(c.x > x - 0.15 && c.x < x + 0.25, "zone {bbox:?} pour un carré en {x}");
        // Calme de nouveau : fin du mouvement après 3 s.
        let mut ended = false;
        for _ in 0..25 {
            ended |= d.update(t, &frame(None, 60)).iter().any(|e| matches!(e, MotionEvent::Ended { .. }));
            t += 0.2;
        }
        assert!(ended && !d.active());
    }

    #[test]
    fn a_light_switched_on_is_not_motion() {
        let mut d = MotionDetector::new(MotionSettings::default());
        let mut t = 0.0;
        for _ in 0..5 {
            d.update(t, &frame(None, 60));
            t += 0.2;
        }
        // Toute l'image s'éclaire d'un coup (lampe, vision de nuit) : pas de mouvement.
        for _ in 0..10 {
            assert!(d.update(t, &frame(None, 140)).is_empty());
            assert!(d.region.is_none());
            t += 0.2;
        }
    }

    #[test]
    fn nothing_is_judged_right_after_the_camera_moved() {
        let mut d = MotionDetector::new(MotionSettings::default());
        d.update(0.0, &frame(None, 60));
        d.update(0.2, &frame(None, 60));
        d.moved(0.3);
        // Pendant la stabilisation, même une vraie différence ne compte pas.
        assert!(d.update(0.5, &frame(Some(0.4), 60)).is_empty());
        assert!(d.region.is_none());
    }

    #[test]
    fn the_reduction_is_cheap() {
        let f = frame(Some(0.5), 60);
        let mut d = MotionDetector::new(MotionSettings::default());
        let t0 = std::time::Instant::now();
        for i in 0..50 {
            d.update(i as f64 * 0.2, &f);
        }
        let per = t0.elapsed().as_secs_f64() / 50.0;
        assert!(per < 0.01, "{:.2} ms par image", per * 1000.0);
    }
}
