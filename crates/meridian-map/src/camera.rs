use crate::archive::Key;
use std::f64::consts::{PI, TAU};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub tilt: f64,
    /// Force Web Mercator even at world scale. Otherwise the globe blends into the plane.
    pub flat: bool,
    /// Effective surface for projection and picking at the current zoom.
    pub globe: bool,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: u32,
    pub h: u32,
    pub angle: f64,
    pub pitch: f64,
    pub min: u8,
    pub max: u8,
}
#[derive(Clone, Copy)]
pub struct Instance {
    pub key: Key,
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}
impl Camera {
    pub fn new([lng, lat]: [f64; 2], z: f64, min: u8, max: u8) -> Self {
        Self {
            flat: false,
            globe: min <= 2 && z < 6.,
            tilt: 0.,
            x: ((lng + 180.) / 360.).rem_euclid(1.),
            y: 0.5 - lat.clamp(-85.05112878, 85.05112878).to_radians().tan().asinh() / TAU,
            z: z.clamp(min as f64, 22f64.max(min as f64)),
            w: 1280,
            h: 800,
            angle: 0.,
            pitch: 0.,
            min,
            max,
        }
    }
    pub fn center(&self) -> [f64; 2] {
        [self.x * 360. - 180., (PI - TAU * self.y).sinh().atan().to_degrees()]
    }
    pub fn world(&self) -> f64 {
        512. * self.z.exp2()
    }
    pub fn metres(&self) -> f64 {
        self.world() / (40075016.686 * self.center()[1].to_radians().cos())
    }
    pub fn lens(&self) -> f64 {
        let t = (self.pitch.to_degrees() / 15.).clamp(0., 1.);
        t * t * (3. - 2. * t) / (1.5 * self.h.max(1) as f64)
    }
    // Invert the perspective intersection with the z=0 plane in world pixels.
    pub fn ground(&self, x: f64, y: f64) -> [f64; 2] {
        if self.globe {
            if let Some([u, lat]) = self.globe_at(x, y) {
                let v = 0.5 - lat.tan().asinh() / TAU;
                return [(u - self.x) * self.world(), (v - self.y) * self.world()];
            }
            return [f64::NAN; 2];
        }
        let (sp, cp) = self.pitch.sin_cos();
        let inv = self.lens();
        let (x, y) = (x - self.w as f64 / 2., y - self.h as f64 / 2.);
        let k = 1. / (cp + y * sp * inv).max(0.1);
        self.unrotate(x * cp * k, y * k)
    }
    fn unrotate(&self, x: f64, y: f64) -> [f64; 2] {
        let (s, c) = self.angle.sin_cos();
        [c * x + s * y, -s * x + c * y]
    }
    pub fn at(&self, x: f64, y: f64) -> [f64; 2] {
        let [dx, dy] = self.ground(x, y);
        [
            ((self.x + dx / self.world()).rem_euclid(1.)) * 360. - 180.,
            (PI - TAU * (self.y + dy / self.world())).sinh().atan().to_degrees(),
        ]
    }
    fn translate(&mut self, dx: f64, dy: f64) {
        self.x = (self.x + dx / self.world()).rem_euclid(1.);
        self.y = (self.y + dy / self.world()).clamp(0., 1.);
    }
    pub fn drag(&mut self, x: f64, y: f64, dx: f64, dy: f64) {
        if self.globe {
            return self.pan_globe([x, y], dx, dy);
        }
        let a = self.ground(x - dx, y - dy);
        let b = self.ground(x, y);
        self.translate(a[0] - b[0], a[1] - b[1])
    }
    pub fn pan(&mut self, dx: f64, dy: f64) {
        self.drag(self.w as f64 * 0.5, self.h as f64 * 0.5, dx, dy)
    }
    // Continue with the ground velocity under the pointer at release. Using
    // the screen centre instead causes a speed change on a tilted map.
    pub fn glide(&mut self, [x, y]: [f64; 2], dx: f64, dy: f64) {
        if self.globe {
            return self.pan_globe([x, y], dx, dy);
        }
        let (sp, cp) = self.pitch.sin_cos();
        let x = x - self.w as f64 * 0.5;
        let y = y - self.h as f64 * 0.5;
        let slope = sp * self.lens();
        let w = cp + y * slope;
        // Directional derivative of ground(), including its horizon clamp.
        let scale = if w > 0.1 { dy * slope / w } else { 0. };
        let [u, v] = self.unrotate((dx - x * scale) * cp, dy - y * scale);
        self.translate(-u / w.max(0.1), -v / w.max(0.1))
    }
    pub fn update_projection(&mut self) {
        self.globe = !self.flat && self.min <= 2 && self.z < 6.;
        // Keep a whole Earth centred. Restore the requested pitch as the
        // near surface fills the viewport, before the Mercator handoff.
        let t = ((self.z - 2.5) / 3.).clamp(0., 1.);
        self.pitch = if self.globe { self.tilt * t * t * (3. - 2. * t) } else { self.tilt };
    }
    pub fn rotate(&mut self, dx: f64, dy: f64) {
        self.angle = (self.angle - (dx * 0.8).to_radians() + PI).rem_euclid(TAU) - PI;
        self.tilt = (self.tilt - (dy * 0.5).to_radians()).clamp(0., 77f64.to_radians());
        self.update_projection()
    }
    pub fn box_zoom(&mut self, [x, y]: [f64; 2], [u, v]: [f64; 2]) {
        let (w, h) = ((x - u).abs(), (y - v).abs());
        if w.min(h) < 4. {
            return;
        }
        let [dx, dy] = self.ground((x + u) * 0.5, (y + v) * 0.5);
        if !dx.is_finite() {
            return;
        }
        let gain = (self.w as f64 / w).min(self.h as f64 / h);
        if gain <= 1. {
            return;
        }
        // Map the selection before moving the camera. Perspective and globe
        // curvature can otherwise crop the lower or far edge after zooming.
        let mut samples = Vec::with_capacity(36);
        for i in 0..=8 {
            let t = i as f64 / 8.;
            let (a, b) = (x + (u - x) * t, y + (v - y) * t);
            for (px, py) in [(a, y), (a, v), (x, b), (u, b)] {
                let [p, q] = self.ground(px, py);
                if p.is_finite() {
                    samples.push([self.x + p / self.world(), self.y + q / self.world()]);
                }
            }
        }
        if samples.is_empty() {
            return;
        }
        let mut target = *self;
        target.translate(dx, dy);
        // A new centre can hide rim points behind the globe. Fit the visible arc.
        if target.globe {
            samples.retain(|&p| target.contains_point(p));
        }
        let (mut lo, hi) = (self.z, (self.z + gain.log2()).min(22.));
        target.z = hi;
        target.update_projection();
        if samples.iter().all(|&point| target.contains_point(point)) {
            lo = hi
        } else {
            // Search below the initial estimate.
            let mut upper = hi;
            for _ in 0..14 {
                let mid = (lo + upper) * 0.5;
                target.z = mid;
                target.update_projection();
                if samples.iter().all(|&point| target.contains_point(point)) { lo = mid } else { upper = mid }
            }
        }
        if lo > self.z + 1e-5 {
            target.z = lo;
            target.update_projection();
            *self = target;
        }
    }
    fn contains_point(&self, [u, v]: [f64; 2]) -> bool {
        let w = self.w as f64 * 0.5;
        let h = self.h as f64 * 0.5;
        if self.globe {
            return self
                .project_globe(Key(0, 0, 0), [(u * 512.) as f32, (v * 512.) as f32])
                .is_some_and(|[x, y]| (x as f64 - w).abs() <= w + 0.01 && (y as f64 - h).abs() <= h + 0.01);
        }
        let (s, c) = self.angle.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let x = ((u - self.x + 0.5).rem_euclid(1.) - 0.5) * self.world();
        let y = (v - self.y) * self.world();
        let b = s * x + c * y;
        let k = 1. - b * sp * self.lens();
        (c * x - s * y).abs() <= w * k + 0.01 && (b * cp).abs() <= h * k + 0.01
    }
    pub fn zoom(&mut self, d: f64, x: f64, y: f64) {
        let new =
            (self.z + d).clamp(if self.min <= 2 { 1. } else { self.min as f64 }, 22f64.max(self.min as f64));
        // Smooth wheel deltas can sum to a few ulps below a tile boundary.
        let new = if (new - new.round()).abs() < 1e-10 { new.round() } else { new };
        if new == self.z {
            return;
        }
        if self.z >= 5.5 {
            self.tilt = self.pitch
        }
        let [dx, dy] = self.ground(x, y);
        let (u, v) = (self.x + dx / self.world(), self.y + dy / self.world());
        self.z = new;
        self.update_projection();
        if !u.is_finite() || !v.is_finite() {
            return;
        }
        if self.globe {
            self.pin_globe(x, y, u, v)
        } else {
            let [a, b] = self.ground(x, y);
            self.x = (u - a / self.world()).rem_euclid(1.);
            self.y = (v - b / self.world()).clamp(0., 1.);
        }
    }
    pub fn visible(&self) -> Vec<Instance> {
        if self.globe {
            let z = self.max.min(2);
            let n = 1u32 << z;
            let mut tiles = vec![];
            for y in 0..n {
                for x in 0..n {
                    tiles.push(Instance {
                        key: Key(z, x, y),
                        x: (x as f64 - self.x * n as f64) as f32 * 512.,
                        y: (y as f64 - self.y * n as f64) as f32 * 512.,
                        scale: 1.,
                    })
                }
            }
            tiles.sort_by_key(|t| ((t.x + 256.).hypot(t.y + 256.)) as u32);
            // Sample the actual visible hemisphere, including the horizon and dateline.
            // Request the next vector level early so both are ready for the dissolve.
            let (lo, hi, _) = self.globe_levels();
            if hi > z {
                let mut nearest = std::collections::HashMap::new();
                for j in 0i32..=12 {
                    for i in 0i32..=20 {
                        let Some([u, v]) = self
                            .world_at_globe(self.w as f64 * i as f64 / 20., self.h as f64 * j as f64 / 12.)
                        else {
                            continue;
                        };
                        if !(0.0..=1.).contains(&v) {
                            continue;
                        }
                        let d = (i - 10).pow(2) + (j - 6).pow(2);
                        for level in lo.max(3)..=hi {
                            let n = (1u32 << level) as f64;
                            let key = Key(
                                level,
                                (u * n).floor() as u32,
                                ((v * n).floor() as u32).min(n as u32 - 1),
                            );
                            let best = nearest.entry(key).or_insert(d);
                            *best = d.min(*best);
                        }
                    }
                }
                // A finer tile only contributes during the dissolve. Fill the
                // current level first, then spend spare pages on finer detail.
                // Rank by the closest sample, independent of scan direction.
                let mut detail: Vec<_> = nearest.into_iter().collect();
                detail.sort_unstable_by_key(|&(Key(z, x, y), d)| (z, d, x, y));
                let mut selected: Vec<_> = detail
                    .into_iter()
                    .take(crate::globe::DETAIL_PAGES)
                    .map(|(key, _)| Instance {
                        key,
                        x: 0.,
                        y: 0.,
                        scale: (self.z - key.0 as f64).exp2() as f32,
                    })
                    .collect();
                selected.extend(tiles);
                return selected;
            }
            return tiles;
        }
        let z = (self.z.floor() as u8).clamp(self.min, self.max);
        let n = 1i64 << z;
        let size = self.world() / n as f64;
        let (x, y) = (self.x * n as f64, self.y * n as f64);
        let (s, c) = self.angle.sin_cos();
        let w = self.w as f64 / 2.;
        let h = self.h as f64 / 2.;
        let corners =
            [[0., 0.], [2. * w, 0.], [2. * w, 2. * h], [0., 2. * h]].map(|[u, v]| self.ground(u, v));
        let bounds = |k: usize| {
            corners.iter().fold((0f64, 0f64), |(lo, hi), p| (lo.min(p[k] / size), hi.max(p[k] / size)))
        };
        let (left, right) = bounds(0);
        let (top, bottom) = bounds(1);
        let (sp, cp) = self.pitch.sin_cos();
        let mut v = vec![];
        for j in ((y + top).floor() as i64).max(0)..((y + bottom).ceil() as i64).min(n) {
            for i in (x + left).floor() as i64..(x + right).ceil() as i64 {
                let (dx, dy) = ((i as f64 - x) * size, (j as f64 - y) * size);
                // Reject tiles fully beyond any side of the camera frustum.
                let mut outside = 15;
                for (u, v) in [(dx, dy), (dx + size, dy), (dx, dy + size), (dx + size, dy + size)] {
                    let (a, b) = (c * u - s * v, s * u + c * v);
                    let k = 1. - b * sp * self.lens();
                    outside &= (a < -w * k) as u8
                        | (((a > w * k) as u8) << 1)
                        | (((b * cp < -h * k) as u8) << 2)
                        | (((b * cp > h * k) as u8) << 3);
                }
                if outside != 0 {
                    continue;
                }
                v.push(Instance {
                    key: Key(z, i.rem_euclid(n) as u32, j as u32),
                    x: dx as f32,
                    y: dy as f32,
                    scale: (size / 512.) as f32,
                });
            }
        }
        v.sort_by_key(|t| ((t.x + 256. * t.scale).hypot(t.y + 256. * t.scale)) as i64);
        v
    }
}
#[test]
fn globe_prefetch_preserves_visible_coverage() {
    // A wide view of Australia used to omit the Northern Territory even
    // after every requested tile had arrived.
    let mut c = Camera::new([137., -23.4], 4.6, 0, 15);
    for (w, h) in [(2279, 917), (3419, 1375)] {
        (c.w, c.h) = (w, h);
        for z in [4.48, 4.6, 4.72, 4.9] {
            c.z = z;
            let active = Camera { max: 4, ..c }.visible();
            let tiles = c.visible();
            assert_eq!(tiles[0].key, Key(4, 14, 9));
            assert!(tiles.iter().any(|t| t.key == Key(4, 13, 8)));
            assert!(tiles.iter().any(|t| t.key.0 == 5));
            assert!(tiles.iter().filter(|t| t.key.0 > 2).count() <= crate::globe::DETAIL_PAGES);
            for tile in active {
                assert!(tiles.iter().any(|t| t.key == tile.key), "missing {:?} at {w}, z{z}", tile.key);
            }
        }
    }
}

#[test]
fn anchor() {
    let mut c = Camera::new([151.78, -32.93], 13., 0, 15);
    let p = c.x + 120. / c.world();
    c.zoom(1.25, 760., 400.);
    assert!((c.x + 120. / c.world() - p).abs() < 1e-14);
    assert!((c.center()[1] + 32.93).abs() < 1e-8);
    c.pan(1e8, 0.);
    assert!(c.visible().iter().all(|i| i.key.1 < 1 << 14));
}
#[test]
fn release_keeps_drag_velocity_at_the_pointer() {
    for tilt in [0_f64, 55., 77.] {
        let mut c = Camera::new([151.21, -33.86], 15., 0, 15);
        c.angle = 0.71;
        c.pitch = tilt.to_radians();
        for at in [[640., 400.], [240., 140.], [910., 720.]] {
            let [x, y] = at;
            let (dx, dy) = (0.001, -0.002);
            let mut dragged = c;
            dragged.drag(x, y, dx, dy);
            let mut released = c;
            released.glide(at, dx, dy);
            assert!((dragged.x - released.x).hypot(dragged.y - released.y) * c.world() < 1e-6);

            let mut split = c;
            for _ in 0..10 {
                split.glide(at, 2., -4.);
            }
            c.glide(at, 20., -40.);
            assert!((split.x - c.x).hypot(split.y - c.y) * c.world() < 1e-6);
        }
    }
}
#[test]
fn pitched_anchor() {
    let mut c = Camera::new([151.78, -32.93], 15., 0, 15);
    c.angle = 0.73;
    c.pitch = 55f64.to_radians();
    let p = c.at(100., 110.);
    c.zoom(0.9, 100., 110.);
    c.drag(150., 210., 50., 100.);
    let q = c.at(150., 210.);
    for i in 0..2 {
        assert!((p[i] - q[i]).abs() < 1e-10)
    }
    for i in 0..=16 {
        for j in 0..=10 {
            let [x, y] = c.ground(i as f64 * 80., j as f64 * 80.);
            assert!(c.visible().iter().any(|t| {
                let dx = x - t.x as f64;
                let dy = y - t.y as f64;
                dx >= -0.01 && dy >= -0.01 && dx.max(dy) < 512. * t.scale as f64 + 0.01
            }));
        }
    }
}
#[test]
fn zoom_round_trip() {
    for (lng, lat) in [(151.777, -32.927), (179.99, 35.), (13., 61.)] {
        let mut c = Camera::new([lng, lat], 2., 0, 15);
        c.angle = 0.32;
        c.tilt = 0.67;
        let fixed = c.at(759., 443.);
        for sign in [1., -1.] {
            for _ in 0..160 {
                c.zoom(sign * 0.125, 759., 443.);
                let q = c.at(759., 443.);
                assert!(
                    (q[0] - fixed[0]).abs() < 0.000001 && (q[1] - fixed[1]).abs() < 0.000001,
                    "{:?} vs {:?} at {}",
                    q,
                    fixed,
                    c.z
                );
                assert_eq!(c.globe, c.z < 6.);
            }
            if sign > 0. {
                assert_eq!(c.z, 22.);
                assert_eq!(c.pitch, c.tilt);
                assert!(c.visible().iter().all(|t| t.key.0 == 15));
            }
        }
        assert_eq!(c.z, 2.);
        assert!(c.globe)
    }
}
#[test]
fn no_jump_at_handoff() {
    let mut c = Camera::new([151., -32.], 5.99999, 0, 15);
    c.angle = -0.31;
    let p = c.at(100., 700.);
    c.zoom(0.00001, 640., 400.);
    let q = c.at(100., 700.);
    assert!((p[0] - q[0]).abs() < 0.001 && (p[1] - q[1]).abs() < 0.001)
}

#[test]
fn world_overview_levels_the_horizon_and_restores_pitch() {
    let mut c = Camera::new([0., 0.], 1.6, 0, 15);
    c.rotate(-9., -130.);
    assert_eq!(c.pitch, 0.);
    assert!(c.globe);
    c.zoom(5., 640., 400.);
    assert!((c.pitch.to_degrees() - 65.).abs() < 1e-8);
    c.flat = true;
    c.zoom(-5., 640., 400.);
    assert!(!c.globe);
    assert_eq!(c.pitch, c.tilt);
}

#[test]
fn world_drag_keeps_direction_across_the_poles_and_rim() {
    for sign in [-1., 1.] {
        for z in [1., 1.6, 2., 3.] {
            let mut c = Camera::new([179., 80. * sign], z, 0, 15);
            (c.w, c.h) = (1600, 500);
            let radius = c.radius();
            // Trace horizontal drags above, through and beyond each pole.
            for offset in [0., 0.17, 0.24, 0.8, 1.05] {
                let y = 250. - sign * radius * offset;
                for i in -60..=60 {
                    let x = 800. + radius * i as f64 / 50.;
                    let before = c.x;
                    let mut released = c;
                    c.drag(x, y, 2., 0.);
                    released.glide([x, y], 2., 0.);
                    assert_eq!(released, c);
                    let west = (before - c.x).rem_euclid(1.) * TAU * radius;
                    assert!((1.99..=4.01).contains(&west), "z{z} at {x},{y}: {west}");
                    assert!((c.center()[1] - 80. * sign).abs() < 1e-8);
                }
            }
        }
    }
}

#[test]
fn world_drag_can_leave_both_polar_limits_in_one_motion() {
    for sign in [-1., 1.] {
        let mut c = Camera::new([20., 80. * sign], 1., 0, 15);
        c.drag(640., 400., 0., sign * 100.);
        assert!((c.center()[1] * sign - 85.05113).abs() < 1e-4);
        let mut split = c;
        c.drag(640., 400., 0., -sign * 80.);
        for i in 0..80 {
            split.drag(640., 400. - sign * i as f64, 0., -sign);
        }
        assert!((split.y - c.y).abs() < 1e-9);
        assert!(c.center()[1].abs() < 65.);
        assert!((c.center()[0] - 20.).abs() < 1e-8);
    }
}

#[test]
fn gestures() {
    for z in [2., 5.5, 12.] {
        let mut c = Camera::new([151., -32.], z, 0, 15);
        c.rotate(25., -40.);
        assert!((c.angle.to_degrees() + 20.).abs() < 1e-8);
        assert!((c.pitch.to_degrees() - if z <= 2.5 { 0. } else { 20. }).abs() < 1e-8);
        let anchor = c.at(670., 430.);
        c.drag(690., 440., 20., 10.);
        let q = c.at(690., 440.);
        if c.globe {
            // On the sphere a drag rotates the view. Check the near-centre
            // feature follows within one pixel rather than pinning its longitude.
            let p = Camera::new(anchor, z, 0, 15);
            let [x, y] = c.project_globe(Key(0, 0, 0), [(p.x * 512.) as f32, (p.y * 512.) as f32]).unwrap();
            assert!((x - 690.).hypot(y - 440.) < 1., "z={z} at {x},{y}");
        } else {
            assert!((anchor[0] - q[0]).abs() < 1e-6 && (anchor[1] - q[1]).abs() < 1e-6);
        }
        c.box_zoom([1010., 640.], [370., 240.]);
        assert!(c.z > z && c.z <= z + 1.);
        assert!((q[0] - c.center()[0]).abs() < 1e-6);
    }
}

#[test]
fn box_flat() {
    let mut c = Camera::new([179.9999, 0.], 10., 0, 15);
    c.box_zoom([320., 200.], [960., 600.]);
    assert_eq!(c.z, 11.);
    c.box_zoom([320., 200.], [320., 600.]);
    assert_eq!(c.z, 11.);
}

#[test]
fn low_pitch() {
    let mut c = Camera::new([151., -33.], 17., 0, 15);
    assert_eq!(c.lens(), 0.);
    for p in [0., 1., 7.5, 14.99, 15., 30.] {
        c.pitch = f64::to_radians(p);
        let [a, b] = c.ground(120., 90.);
        let (s, co) = c.pitch.sin_cos();
        let w = 1. - b * s * c.lens();
        assert!((640. + a / w - 120.).abs() < 1e-7 && (400. + b * co / w - 90.).abs() < 1e-7);
    }
}

// Ease in zoom space and move the centre in inverse scale. For an unpitched
// view, the selected point travels along a straight screen-space path.
pub struct Flight {
    start: Camera,
    end: Camera,
    duration: f64,
}
impl Flight {
    pub fn boxed(start: &Camera, a: [f64; 2], b: [f64; 2]) -> Option<Self> {
        let mut end = *start;
        end.box_zoom(a, b);
        let dz = end.z - start.z;
        (dz > 0.).then(|| Self { start: *start, end, duration: (0.36 + 0.085 * dz).min(0.92) })
    }
    pub fn sample(&self, c: &mut Camera, seconds: f64) -> bool {
        let u = (seconds / self.duration).clamp(0., 1.);
        let t = u * u * (3. - 2. * u);
        let (a, b) = (&self.start, &self.end);
        let dz = b.z - a.z;
        let k = (1. - (-dz * t).exp2()) / (1. - (-dz).exp2());
        c.x = (a.x + ((b.x - a.x + 0.5).rem_euclid(1.) - 0.5) * k).rem_euclid(1.);
        c.y = a.y + (b.y - a.y) * k;
        c.z = a.z + dz * t;
        c.update_projection();
        u >= 1.
    }
}
#[test]
fn animated_box() {
    let a = Camera::new([179.99, 0.], 5.7, 0, 15);
    let mut c = a;
    let f = Flight::boxed(&a, [720., 280.], [935., 470.]).unwrap();
    for step in 0..=100 {
        let z = c.z;
        let x = c.x;
        let done = f.sample(&mut c, step as f64 / 100.);
        assert!(c.z >= z && c.z <= f.end.z + 1e-10);
        assert!(((c.x - x + 0.5).rem_euclid(1.) - 0.5).abs() < 0.01);
        if done {
            break;
        }
    }
    assert!((c.x - f.end.x).abs() < 1e-10 && (c.y - f.end.y).abs() < 1e-10 && (c.z - f.end.z).abs() < 1e-10);
    assert!(Flight::boxed(&a, [0., 0.], [1., 1.]).is_none());
}
