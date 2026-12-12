// Build a single batch of projected strips, with extra cross sections near bends.
// Paths and ferries use screen pixels. Tracks and pedestrian crossings use
// ground coordinates so the repeating marks stay put under zoom and pitch.
use crate::camera::{Camera, Instance};
type Point = [f32; 2];
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Dash = 40,
    Path,
    Track,
    Crossing,
}
pub struct Route {
    pub kind: Kind,
    pub points: Vec<Point>,
    pub width: f32,
    pub dash: [f32; 2],
    pub color: u32,
}
impl Route {
    pub fn paint(&self, z: f64) -> (u32, f32, [f32; 2]) {
        let t = ((z as f32 - 13.) / 4.).clamp(0., 1.);
        match self.kind {
            Kind::Dash => (self.color, self.width, self.dash),
            Kind::Path => (self.color, self.width * (0.45 + 0.55 * t), self.dash),
            // Width, stripe and gap in z15 map units. About 3 m wide in Sydney.
            Kind::Crossing => (self.color, 1.5, [0.29, 0.35]),
            Kind::Track => {
                // Style width is the gauge in pixels at z18. Carry distances
                // in z15 map units, independent of camera and source zoom.
                let gauge = self.width / 8.;
                (self.color, gauge, [gauge * 0.09, gauge * 0.91])
            }
        }
    }
}
pub type Vertex = [f32; 6];
fn clip(a: Point, b: Point) -> Option<(Point, Point)> {
    let (mut lo, mut hi) = (0f32, 1f32);
    for i in 0..2 {
        let d = b[i] - a[i];
        if d == 0. {
            if !(0.0..512.).contains(&a[i]) {
                return None;
            }
            continue;
        }
        let (s, t) = (-a[i] / d, (512. - a[i]) / d);
        lo = lo.max(s.min(t));
        hi = hi.min(s.max(t));
    }
    let pt = |t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    (hi > lo).then(|| (pt(lo), pt(hi)))
}
fn normal(a: Point, b: Point) -> Point {
    let (x, y) = (b[0] - a[0], b[1] - a[1]);
    let len = x.hypot(y).max(1e-6);
    [-y / len, x / len]
}

fn join(a: Point, b: Point) -> Point {
    // Intersect the two offset lines. Bound the miter at sharp reversals.
    let d = (1. + a[0] * b[0] + a[1] * b[1]).max(0.5);
    [(a[0] + b[0]) / d, (a[1] + b[1]) / d]
}

fn ground_strip(
    out: &mut Vec<Vertex>,
    c: &Camera,
    t: Instance,
    r: &Route,
    camera: impl Fn(Point) -> [f32; 3],
) {
    let units = (15. - t.key.0 as f32).exp2();
    let (_, width, _) = r.paint(c.z);
    // Allow for the outer ends of sleepers and a subpixel smoothing margin.
    let pixel = units / t.scale;
    let half = if r.kind == Kind::Track { width * 0.84 } else { width * 0.5 + pixel }.max(2.4 * pixel);
    let offset = half / units;
    let mut distance = 0.;
    let length = |a: Point, b: Point| (a[0] - b[0]).hypot(a[1] - b[1]) * units;
    for (i, pair) in r.points.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        // Accumulate on the original path, even outside the tile or behind the camera.
        let start = distance;
        distance += length(a, b);
        let Some((p, q)) = clip(a, b) else { continue };
        if a == b {
            continue;
        }
        let n = normal(a, b);
        let left = if p == a && i > 0 { join(normal(r.points[i - 1], a), n) } else { n };
        let right = if q == b && i + 2 < r.points.len() { join(n, normal(b, r.points[i + 2])) } else { n };
        let cross = |p: Point, m: Point, along: f32| {
            [1., -1.].map(|sign| {
                let [x, y, w] = camera([p[0] + m[0] * offset * sign, p[1] + m[1] * offset * sign]);
                [x, y, along, half * sign, r.kind as u8 as f32, w]
            })
        };
        let shift = |p: Point, d: f32| [p[0] + n[1] * d / units, p[1] - n[0] * d / units];
        let skew = |m: Point| (m[0] * n[1] - m[1] * n[0]).abs();
        let from = start + length(a, p);
        let to = start + length(a, q);
        // A mapped crossing can turn a corner into the next crossing. Stop
        // the bars short of the kerb instead of folding them around it.
        let end = |p, m, along, sign| {
            if r.kind == Kind::Crossing && skew(m) > 0.4 {
                let d = sign * (width * 0.6).min((to - from) * 0.45);
                (shift(p, d), n, along + d)
            } else {
                (p, m, along)
            }
        };
        let (p, left, from) = end(p, left, from, 1.);
        let (q, right, to) = end(q, right, to, -1.);
        let mut prev = cross(p, left, from);
        let mut emit = |[w, x]: [Vertex; 2]| {
            let [u, v] = prev;
            out.extend_from_slice(&[u, v, w, w, v, x]);
            prev = [w, x];
        };
        // Confine any skew to the immediate bend rather than shearing the
        // markings along the entire segment.
        let inset = (half * 1.6).min((to - from) * 0.45);
        if skew(left) > 0.01 {
            emit(cross(shift(p, inset), n, from + inset));
        }
        if skew(right) > 0.01 {
            emit(cross(shift(q, -inset), n, to - inset));
        }
        emit(cross(q, right, to));
    }
}
pub fn append(out: &mut Vec<Vertex>, c: &Camera, t: Instance, r: &Route) {
    let (s, co) = (c.angle as f32).sin_cos();
    let (sp, cp) = (c.pitch as f32).sin_cos();
    let (w, h, inv) = (c.w as f32, c.h as f32, c.lens() as f32);
    let camera = |[x, y]: Point| {
        let (a, b) = (t.x + x * t.scale, t.y + y * t.scale);
        let dy = a * s + b * co;
        let d = 1. - dy * sp * inv;
        [a * co - b * s, dy * cp, d]
    };
    if matches!(r.kind, Kind::Track | Kind::Crossing) {
        ground_strip(out, c, t, r, camera);
        return;
    }
    let project = |[x, y, d]: [f32; 3]| [w * 0.5 + x / d, h * 0.5 + y / d];
    let (_, width, _) = r.paint(c.z);
    let units = (15. - t.key.0 as f32).exp2();
    let mut distance = 0.;
    // Accumulate before clipping. Neither viewport motion nor the moving
    // near plane can change a point's distance from the route origin.
    for pair in r.points.windows(2) {
        let length = |p: Point| (p[0] - pair[0][0]).hypot(p[1] - pair[0][1]) * units;
        let start = distance;
        if r.kind == Kind::Dash {
            distance += length(pair[1]);
        }
        let Some((p, q)) = clip(pair[0], pair[1]) else {
            continue;
        };
        // Clip before the perspective divide. A long route can cross the
        // screen even when one endpoint is behind the camera. Keep distance
        // fractions relative to the tile segment as the near cut moves.
        let (mut a, mut b) = (camera(p), camera(q));
        let (mut lo, mut hi) = (0., 1.);
        const NEAR: f32 = 0.1;
        if a[2] < NEAR || b[2] < NEAR {
            if a[2] < NEAR && b[2] < NEAR {
                continue;
            }
            let f = (NEAR - a[2]) / (b[2] - a[2]);
            let cut = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, NEAR];
            if a[2] < NEAR {
                (a, lo) = (cut, f);
            } else {
                (b, hi) = (cut, f);
            }
        }
        let ([x, y], [u, v]) = (project(a), project(b));
        let len = (u - x).hypot(v - y);
        if len < 0.001 {
            continue;
        }
        let half = width * 0.5 + 0.75;
        if x.min(u) > w + half || y.min(v) > h + half || x.max(u) < -half || y.max(v) < -half {
            continue;
        }
        let (begin, end) = if r.kind == Kind::Dash {
            let from = start + length(p);
            let span = length(q) - length(p);
            (from + lo * span, from + hi * span)
        } else {
            (0., 0.)
        };
        let (nx, ny) = ((y - v) / len, (u - x) / len);
        for (px, py, along, side, depth) in [
            (x, y, begin, half, a[2]),
            (x, y, begin, -half, a[2]),
            (u, v, end, half, b[2]),
            (u, v, end, half, b[2]),
            (x, y, begin, -half, a[2]),
            (u, v, end, -half, b[2]),
        ] {
            let inv_w = if r.kind == Kind::Dash { depth.recip() } else { 1. };
            out.push([px + nx * side, py + ny * side, along * inv_w, side, r.kind as u8 as f32, inv_w]);
        }
    }
}
#[test]
fn screen_width() {
    let r = Route {
        kind: Kind::Dash,
        points: vec![[-4., 256.], [516., 256.]],
        width: 1.25,
        dash: [8., 6.],
        color: 0,
    };
    for pitch in [0., 0.8] {
        for z in [14., 15., 17., 20., 22.] {
            let mut c = Camera::new([151., -33.], z, 0, 15);
            c.pitch = pitch;
            let scale = (z - 15.).exp2() as f32;
            let mut verts = vec![];
            append(
                &mut verts,
                &c,
                Instance { key: crate::archive::Key(15, 0, 0), x: -256. * scale, y: -256. * scale, scale },
                &r,
            );
            assert_eq!(verts.len(), 6);
            assert_eq!(verts[0][1] - verts[1][1] - 1.5, 1.25);
            assert_eq!(verts[2][2] - verts[0][2], 512.);
        }
    }
}

#[test]
fn stable_centre_during_zoom() {
    let r = Route {
        kind: Kind::Dash,
        points: vec![[0., 256.], [200., 256.], [512., 256.]],
        width: 1.15,
        dash: [9., 6.],
        color: 0,
    };

    for i in 0..120 {
        let z = 15. + i as f64 / 24.;
        let c = Camera::new([151., -33.], z, 0, 15);
        let mut v = vec![];
        let scale = (z - 15.).exp2() as f32;
        append(
            &mut v,
            &c,
            Instance {
                key: crate::archive::Key(15, 30147, 19663),
                x: -256. * scale,
                y: -256. * scale,
                scale,
            },
            &r,
        );
        let seg = v.as_chunks::<6>().0.iter().find(|a| a[0][0] <= 640. && a[2][0] >= 640.).unwrap();
        for x in [481., 640., 799.] {
            let t = (x - seg[0][0]) / (seg[2][0] - seg[0][0]);
            let along = seg[0][2] + t * (seg[2][2] - seg[0][2]);
            assert!((along - (256. + (x - 640.) / scale)).abs() < 0.001);
        }
    }
}
#[test]
fn track_map_units_and_path_cap() {
    for kind in [Kind::Track, Kind::Path] {
        let r = Route { kind, points: vec![], width: 3., dash: [1., 1.], color: 0 };
        assert_eq!(r.paint(17.), r.paint(22.));
        assert!((r.paint(14.999).1 - r.paint(15.001).1).abs() < 0.01);
    }
}

#[test]
fn pitched_routes_crossing_camera_remain_visible() {
    for ends in [[0., 512.], [512., 0.]] {
        let r = Route {
            kind: Kind::Dash,
            points: ends.map(|y| [256., y]).to_vec(),
            width: 1.15,
            dash: [8., 5.],
            color: 0,
        };
        for z in [20., 21., 22.] {
            let mut c = Camera::new([151., -33.], z, 0, 15);
            c.pitch = 0.8;
            let scale = (z - 15.).exp2() as f32;
            let mut vertices = vec![];
            append(
                &mut vertices,
                &c,
                Instance {
                    key: crate::archive::Key(15, 30147, 19663),
                    x: -256. * scale,
                    y: -256. * scale,
                    scale,
                },
                &r,
            );
            assert_eq!(vertices.len(), 6);
            assert!(vertices.iter().flatten().all(|v| v.is_finite()));
            let (a, b) = (vertices[0][1], vertices[2][1]);
            assert!(a.min(b) < 0. && a.max(b) > c.h as f32);
            let t = (c.h as f32 * 0.5 - a) / (b - a);
            let interp = |i: usize| vertices[0][i] * (1. - t) + vertices[2][i] * t;
            assert!((interp(2) / interp(5) - 256.).abs() < 0.01);
        }
    }
}

#[test]
fn tracks_share_miters_and_keep_ground_spacing() {
    let track = Route {
        kind: Kind::Track,
        points: vec![[-2., 250.], [256., 250.], [259., 254.]],
        width: 5.8,
        dash: [1., 1.],
        color: 0,
    };
    for z in [17.5, 18.6, 20.5, 22.] {
        let mut camera = Camera::new([151., -33.], z, 0, 15);
        camera.pitch = 0.8;
        camera.angle = 0.25;
        let scale = (z - 15.).exp2() as f32;
        let mut vertices = vec![];
        append(
            &mut vertices,
            &camera,
            Instance {
                key: crate::archive::Key(15, 30147, 19663),
                x: -256. * scale,
                y: -250. * scale,
                scale,
            },
            &track,
        );
        assert_eq!(vertices.len(), 24);
        // The clipped two units at the start contribute to the sleeper phase.
        assert_eq!(vertices[0][2], 2.);
        assert_eq!(vertices[8][2], 258.);
        assert_eq!(vertices[20][2], 263.);
        assert_eq!(vertices[8], vertices[12]);
        assert_eq!(vertices[11], vertices[13]);
        // Opposite corners on the straight share a perpendicular section.
        assert_eq!(vertices[2][2], vertices[5][2]);
        assert!(vertices[2][2] > 256.);
        assert!(
            ((vertices[2][0] - vertices[5][0]) * 0.25f32.cos()
                + (vertices[2][1] - vertices[5][1]) * 0.25f32.sin() / camera.pitch.cos() as f32)
                .abs()
                < 0.001
        );
        assert_ne!(vertices[0][5], vertices[2][5]);
    }
}
