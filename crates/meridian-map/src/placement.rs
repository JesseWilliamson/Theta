// Track geographic anchors across tile replacements. Vertices are cached relative
// to their anchor so a disappearing label still follows the camera during fade.
use crate::{archive::Key, camera::Camera};
use std::time::Instant;
type Vertex = [f32; 6];
type Point = [f32; 2];
#[derive(Default)]
struct Track {
    name: String,
    icon: u8,
    world: [f64; 2],
    pos: Point,
    alpha: f32,
    missing: f32,
    vertices: Vec<Vertex>,
}
fn dist(a: Point, b: Point) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}
fn project(c: &Camera, [u, v]: [f64; 2]) -> Option<Point> {
    if c.globe {
        return c.project_globe(Key(0, 0, 0), [(u * 512.) as f32, (v * 512.) as f32]);
    }
    let a = ((u - c.x + 0.5).rem_euclid(1.) - 0.5) * c.world();
    let b = (v - c.y) * c.world();
    let (s, co) = c.angle.sin_cos();
    let dy = a * s + b * co;
    let d = 1. - dy * c.pitch.sin() * c.lens();
    (d > 0.1).then_some([
        c.w as f32 * 0.5 + ((a * co - b * s) / d) as f32,
        c.h as f32 * 0.5 + (dy * c.pitch.cos() / d) as f32,
    ])
}
#[derive(Default)]
pub struct Placement {
    old: Vec<Track>,
    current: Vec<Track>,
    boxes: Vec<[f32; 4]>,
    camera: Option<Camera>,
    last: Option<Instant>,
    dt: f32,
    pub animating: bool,
    pub sweep: bool,
    keep_history: bool,
}
impl Placement {
    pub fn begin(&mut self, c: &Camera, interactive: bool, reset: bool) {
        self.keep_history = interactive || self.sweep;
        let now = Instant::now();
        self.dt = if self.sweep {
            1. / 30.
        } else if interactive {
            self.last.map_or(1., |t| now.duration_since(t).as_secs_f32().min(0.05))
        } else {
            1.
        };
        self.last = Some(now);
        self.camera = Some(*c);
        self.animating = false;
        self.boxes.clear();
        std::mem::swap(&mut self.old, &mut self.current);
        if reset || self.dt >= 1. {
            self.old.clear()
        }
        self.old.retain_mut(|t| {
            if let Some(p) = project(c, t.world) {
                t.pos = p;
                p[0] > -200. && p[1] > -100. && p[0] < c.w as f32 + 200. && p[1] < c.h as f32 + 100.
            } else {
                false
            }
        });
    }
    pub fn len(&self) -> usize {
        self.current.len()
    }
    pub fn duplicate(&self, name: &str, p: Point) -> bool {
        self.current.iter().any(|t| t.name == name && dist(p, t.pos) < 340. * 340.)
    }
    fn find(&self, name: &str, icon: u8, p: Point) -> Option<usize> {
        let mut best = if matches!(icon, 8 | 9) { 48. * 48. } else { 20. * 20. };
        let mut index = None;
        for (i, t) in self.old.iter().enumerate() {
            if icon == t.icon && name == t.name {
                let d = dist(p, t.pos);
                if d < best {
                    best = d;
                    index = Some(i)
                }
            }
        }
        index
    }
    pub fn retained(&self, name: &str, icon: u8, p: Point) -> bool {
        self.find(name, icon, p).is_some_and(|i| self.old[i].missing <= 0.08)
    }
    #[cfg(feature = "labels")]
    pub fn route(&self, name: &str, icon: u8) -> Option<Point> {
        self.old.iter().find(|t| t.icon == icon && t.name == name && t.missing <= 0.08).map(|t| t.pos)
    }
    pub fn reserve(&mut self, [x, y, rx, ry]: [f32; 4], force: bool) -> bool {
        if !force && self.boxes.iter().any(|&[u, v, a, b]| (x - u).abs() < a + rx && (y - v).abs() < b + ry) {
            return false;
        }
        self.boxes.push([x, y, rx, ry]);
        true
    }
    pub fn place(&mut self, name: &str, icon: u8, p: Point, verts: &mut [Vertex]) {
        let c = self.camera.as_ref().unwrap();
        let mut t = if let Some(i) = self.find(name, icon, p) {
            self.old.swap_remove(i)
        } else {
            Track { name: name.to_owned(), icon, ..Default::default() }
        };
        let [dx, dy] = c.ground(p[0] as f64, p[1] as f64);
        t.world = [c.x + dx / c.world(), c.y + dy / c.world()];
        t.pos = p;
        t.missing = 0.;
        t.alpha = (t.alpha + self.dt / 0.24).min(1.);
        self.animating |= t.alpha < 1.;
        t.vertices.clear();
        if !self.keep_history {
            self.current.push(t);
            return;
        }
        for v in verts {
            v[5] = t.alpha;
            let mut local = *v;
            local[0] -= p[0];
            local[1] -= p[1];
            t.vertices.push(local)
        }
        self.current.push(t)
    }
    pub fn finish(&mut self, verts: &mut Vec<Vertex>) {
        for mut t in self.old.drain(..) {
            t.missing += self.dt;
            if t.missing > 0.08 {
                t.alpha -= self.dt / 0.24;
            }
            if t.alpha <= 0. {
                continue;
            }
            self.animating = true;
            verts.extend(t.vertices.iter().map(|&v| {
                let mut a = v;
                a[0] += t.pos[0];
                a[1] += t.pos[1];
                a[5] = t.alpha;
                a
            }));
            self.current.push(t)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_name_and_zoom_boundary() {
        let mut p = Placement { sweep: true, ..Default::default() };
        let mut c = Camera::new([151., -33.], 14.99, 0, 15);
        c.angle = 0.32;
        c.tilt = 0.6;
        c.update_projection();
        for i in 0..40 {
            c.z = if i % 2 == 0 { 14.99 } else { 15.01 };
            p.begin(&c, false, false);
            for x in [230., 855.] {
                let a = [x, 315.];
                assert_eq!(p.retained("Central", 3, a), i > 0);
                assert!(!p.duplicate("Central", a));
                assert!(p.reserve([x, 315., 45., 15.], false));
                assert!(!p.reserve([x + 72., 318., 40., 15.], false));
                let mut v = [[x, 315., 0., 0., 0., 1.]];
                p.place("Central", 3, a, &mut v);
                if i > 8 {
                    assert_eq!(v[0][5], 1.)
                }
            }
            p.finish(&mut vec![]);
            assert_eq!(p.len(), 2);
        }
    }
    #[test]
    fn tile_gap_during_pan() {
        let mut p = Placement { sweep: true, ..Default::default() };
        let mut c = Camera::new([151., -33.], 15., 0, 15);
        let mut v = [[350., 176., 0., 0., 0., 1.]];
        for _ in 0..10 {
            p.begin(&c, false, false);
            p.place("Cafe", 4, [350., 180.], &mut v);
            p.finish(&mut vec![])
        }
        c.x += 30. / c.world();
        p.begin(&c, false, false);
        assert!(p.retained("Cafe", 4, [320., 180.]));
        assert!(!p.retained("Cafe", 4, [350., 180.]));
        let mut faded = vec![];
        p.finish(&mut faded);
        assert_eq!(faded[0][5], 1.);
        assert!((faded[0][0] - 320.).abs() < 0.01);
        for _ in 0..12 {
            p.begin(&c, false, false);
            p.finish(&mut vec![])
        }
        assert!(!p.animating);
        assert_eq!(p.len(), 0);
    }
}
