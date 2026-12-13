// Pitched Earth. The inverse pixel-to-sphere mapping avoids tessellation
// cracks, antimeridian seams and drawing the far side.
#![allow(unsafe_op_in_unsafe_fn)]
use crate::{archive::Key, camera::Camera};
use anyhow::Result;
use glow::{Context as Gl, HasContext};
use std::f64::consts::{PI, TAU};
pub(crate) const DETAIL_PAGES: usize = 24;
pub struct Globe {
    pub fb: glow::Framebuffer,
    tex: glow::Texture,
    p: glow::Program,
    pub detail: glow::Texture,
    pub detail_fb: glow::Framebuffer,
    pub pages: [Option<Key>; DETAIL_PAGES],
    pub lookup: [i32; 128],
    pub loaded: u64,
    pub z: u8,
}
impl Globe {
    pub unsafe fn new(g: &Gl, z: u8, bg: [f32; 3]) -> Result<Self> {
        let p = crate::gpu::program(
            g,
            r#"#version 330 core
 void main(){vec2 q=vec2((gl_VertexID<<1)&2,gl_VertexID&2);
 gl_Position=vec4(q*2.-1.,0.,1.);}"#,
            include_str!("globe.frag"),
        )?;
        let tex = g.create_texture().unwrap();
        g.bind_texture(glow::TEXTURE_2D, Some(tex));
        let size = 1024 << z;
        g.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            size,
            size,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        g.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        g.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
        let fb = g.create_framebuffer().unwrap();
        g.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
        g.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
        g.clear_color(bg[0], bg[1], bg[2], 1.);
        g.clear(glow::COLOR_BUFFER_BIT);
        g.bind_framebuffer(glow::FRAMEBUFFER, None);
        g.generate_mipmap(glow::TEXTURE_2D);
        let detail = g.create_texture().unwrap();
        let detail_fb = g.create_framebuffer().unwrap();
        let target = glow::TEXTURE_2D_ARRAY;
        g.bind_texture(target, Some(detail));
        g.tex_image_3d(
            target,
            0,
            glow::RGBA8 as i32,
            1024,
            1024,
            DETAIL_PAGES as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        for param in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
            g.tex_parameter_i32(target, param, glow::CLAMP_TO_EDGE as i32);
        }
        g.tex_parameter_i32(target, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        Ok(Self {
            detail,
            detail_fb,
            pages: [None; DETAIL_PAGES],
            lookup: [-1; 128],
            p,
            tex,
            fb,
            loaded: 0,
            z,
        })
    }
    pub unsafe fn display(
        &self,
        g: &Gl,
        c: &Camera,
        dirty: bool,
        backing: [f32; 3],
        target: Option<glow::Framebuffer>,
        size: [i32; 2],
    ) {
        g.bind_framebuffer(glow::FRAMEBUFFER, target);
        g.viewport(0, 0, size[0], size[1]);
        g.active_texture(glow::TEXTURE0);
        g.bind_texture(glow::TEXTURE_2D, Some(self.tex));
        if dirty {
            g.generate_mipmap(glow::TEXTURE_2D)
        }
        g.use_program(Some(self.p));
        g.uniform_2_f32(
            g.get_uniform_location(self.p, "pixelScale").as_ref(),
            c.w as f32 / size[0] as f32,
            c.h as f32 / size[1] as f32,
        );
        g.uniform_1_i32(
            g.get_uniform_location(self.p, "atmosphere").as_ref(),
            i32::from(cfg!(feature = "atmosphere")),
        );
        g.uniform_3_f32_slice(g.get_uniform_location(self.p, "backing").as_ref(), &backing);
        g.active_texture(glow::TEXTURE1);
        g.bind_texture(glow::TEXTURE_2D_ARRAY, Some(self.detail));
        g.uniform_1_i32(g.get_uniform_location(self.p, "detail").as_ref(), 1);
        g.uniform_1_i32_slice(g.get_uniform_location(self.p, "pages[0]").as_ref(), &self.lookup);
        let (lo, hi, t) = c.globe_levels();
        g.uniform_3_f32(g.get_uniform_location(self.p, "levels").as_ref(), lo as f32, hi as f32, t);
        g.active_texture(glow::TEXTURE0);
        let k = c.curvature();
        let lat = latitude(c.virtual_y(c.y));
        g.uniform_3_f32(
            g.get_uniform_location(self.p, "projection").as_ref(),
            k as f32,
            c.y as f32,
            c.world() as f32,
        );
        g.uniform_4_f32(
            g.get_uniform_location(self.p, "view").as_ref(),
            c.w as f32 * 0.5,
            c.h as f32 * 0.5,
            c.radius() as f32,
            c.x as f32,
        );
        g.uniform_4_f32(
            g.get_uniform_location(self.p, "orientation").as_ref(),
            lat.sin() as f32,
            lat.cos() as f32,
            c.angle.sin() as f32,
            c.angle.cos() as f32,
        );
        g.uniform_3_f32(
            g.get_uniform_location(self.p, "tilt").as_ref(),
            c.pitch.sin() as f32,
            c.pitch.cos() as f32,
            c.perspective() as f32,
        );
        g.draw_arrays(glow::TRIANGLES, 0, 3)
    }
    pub unsafe fn free(self, g: &Gl) {
        g.delete_framebuffer(self.fb);
        g.delete_framebuffer(self.detail_fb);
        g.delete_texture(self.detail);
        g.delete_texture(self.tex);
        g.delete_program(self.p)
    }
}
fn latitude(y: f64) -> f64 {
    (PI - TAU * y).sinh().atan()
}
fn ordinate(lat: f64) -> f64 {
    0.5 - lat.tan().asinh() / TAU
}
impl Camera {
    pub fn globe_levels(&self) -> (u8, u8, f32) {
        let lo = (self.z.floor() as u8).max(2).min(self.max);
        let hi = if self.z.fract() >= 0.48 && self.z >= 2. { (lo + 1).min(self.max) } else { lo };
        let t = ((self.z.fract() - 0.62) / 0.34).clamp(0., 1.);
        (lo, hi, (t * t * (3. - 2. * t)) as f32)
    }
    // Shrink coordinates around the equator on a growing virtual sphere.
    // At zero curvature, local derivatives equal the flat Mercator pixel scale.
    pub fn curvature(&self) -> f64 {
        let t = (6. - self.z).clamp(0., 1.);
        (t * t * (3. - 2. * t)).max(0.000001)
    }
    pub fn virtual_y(&self, y: f64) -> f64 {
        0.5 + (y - 0.5) * self.curvature()
    }
    pub fn radius(&self) -> f64 {
        let k = self.curvature();
        let overview = 0.445 * self.w.min(self.h).max(1) as f64 * (self.z - 2.).exp2();
        let flat = self.world() / TAU;
        // Keep the centre scale continuous even at high latitudes and large windows.
        let t = ((self.z - 2.) / 3.).clamp(0., 1.);
        let blend = t * t * (3. - 2. * t);
        let local = flat / latitude(self.virtual_y(self.y)).cos().max(0.22);
        overview * (local / overview).powf(blend) / k
    }
    pub fn project_globe(&self, Key(z, x, y): Key, pt: [f32; 2]) -> Option<[f32; 2]> {
        let n = (1u32 << z) as f64;
        let delta = ((x as f64 + pt[0] as f64 / 512.) / n - self.x + 0.5).rem_euclid(1.) - 0.5;
        let dl = TAU * delta * self.curvature();
        let lat = latitude(self.virtual_y((y as f64 + pt[1] as f64 / 512.) / n));
        let (s, c) = latitude(self.virtual_y(self.y)).sin_cos();
        let (sl, cl) = lat.sin_cos();
        let (sa, ca) = self.angle.sin_cos();
        let east = cl * dl.sin();
        let north = c * sl - s * cl * dl.cos();
        let (x, y, z) = (ca * east + sa * north, ca * north - sa * east, sl * s + cl * c * dl.cos() - 1.);
        let (sp, cp) = self.pitch.sin_cos();
        let b = self.perspective();
        if cp * (1. + z) - sp * y + b * z < 0.08 {
            return None;
        }
        let scale = self.radius() / (1. + b * (y * sp - z * cp));
        Some([
            (self.w as f64 * 0.5 + scale * x) as f32,
            (self.h as f64 * 0.5 - scale * (y * cp + z * sp)) as f32,
        ])
    }
    pub fn perspective(&self) -> f64 {
        let t = ((self.z - 2.) * 0.5).clamp(0., 1.);
        let k = self.curvature();
        self.radius() * t * t * (3. - 2. * t) * (k / (1.5 * self.h.max(1) as f64) + (1. - k) * self.lens())
    }
    /// Coverage for a screen-space overlay. Fade inside the tangent ray
    /// over one filter footprint so a scaled preview cannot paint the sky.
    pub fn globe_mask(&self, feather: f64) -> impl Fn([f64; 2]) -> f64 + use<> {
        let (cx, cy) = (self.w as f64 * 0.5, self.h as f64 * 0.5);
        let radius = self.radius();
        let (sp, cp) = self.pitch.sin_cos();
        let b = self.perspective();
        // Expanded ray discriminant, quadratic in screen coordinates.
        let xx = 1. + 2. * b * cp;
        let yy = xx - (b * sp).powi(2);
        let y1 = sp * (1. + b * cp);
        move |[x, y]| {
            let (x, y) = ((x - cx) / radius, (cy - y) / radius);
            let disc = cp * cp - xx * x * x - y * (2. * y1 + yy * y);
            if disc <= 0. || cp <= b * (x * x + y * y + sp * y) {
                return 0.;
            }
            // Divide by the gradient to keep the edge the same width at any pitch.
            let grad = 2. * ((xx * x).powi(2) + (yy * y + y1).powi(2)).sqrt();
            (disc * radius / (grad * feather)).min(1.)
        }
    }

    // Ray intersection in coordinates centred on the camera target.
    fn ray(&self, x: f64, y: f64) -> Option<[f64; 3]> {
        self.rays()(x, y)
    }
    fn rays(&self) -> impl Fn(f64, f64) -> Option<[f64; 3]> + use<> {
        let radius = self.radius();
        let (cx, cy) = (self.w as f64 * 0.5, self.h as f64 * 0.5);
        let (sp, cp) = self.pitch.sin_cos();
        let (sa, ca) = self.angle.sin_cos();
        let b = self.perspective();
        move |x, y| {
            let x = (x - cx) / radius;
            let y = (cy - y) / radius;
            let r = x * x + y * y;
            let h = cp - b * (r + sp * y);
            let f = r + 2. * sp * y;
            let disc = h * h - (1. + b * b * r) * f;
            if disc < 0. || h <= 0. {
                return None;
            }
            let d = -f / (h + disc.sqrt());
            let w = 1. - d * b;
            let (x, y, z) = (x * w, y * w * cp - d * sp, 1. + y * w * sp + d * cp);
            Some([ca * x - sa * y, sa * x + ca * y, z])
        }
    }
    pub fn globe_at(&self, x: f64, y: f64) -> Option<[f64; 2]> {
        let [u, v] = self.world_at_globe(x, y)?;
        (0.0..=1.).contains(&v).then(|| [u, latitude(v)])
    }
    /// World fractions for query geometry. Unlike the tile camera, data can
    /// extend into the polar caps beyond the Web Mercator tile pyramid.
    pub fn world_at_globe(&self, x: f64, y: f64) -> Option<[f64; 2]> {
        self.globe_sampler()([x, y])
    }
    /// Reuse camera constants when inverse-projecting a density field.
    pub fn globe_sampler(&self) -> impl Fn([f64; 2]) -> Option<[f64; 2]> + use<> {
        let rays = self.rays();
        let (s, c) = latitude(self.virtual_y(self.y)).sin_cos();
        let k = self.curvature();
        let center = self.x;
        move |[x, y]| {
            let [east, north, z] = rays(x, y)?;
            let lat = (s * z + c * north).clamp(-1., 1.).asin();
            let u = east.atan2(c * z - s * north) / (TAU * k);
            let v = 0.5 + (ordinate(lat) - 0.5) / k;
            if u.abs() > 0.5 {
                return None;
            }
            Some([(center + u).rem_euclid(1.), v])
        }
    }
    // Solve the inverse rotation for the new camera centre at a fixed pointer.
    pub fn pin_globe(&mut self, x: f64, y: f64, u: f64, v: f64) {
        // The pixel scale depends on latitude. Iterate to keep the pointer fixed.
        for _ in 0..24 {
            let prev = self.y;
            self.pin_step(x, y, u, v);
            if (self.y - prev).abs() < 1e-14 {
                break;
            }
        }
    }
    fn pin_step(&mut self, x: f64, y: f64, u: f64, v: f64) {
        let Some([east, north, z]) = self.ray(x, y) else {
            return;
        };
        let r = z.hypot(north);
        if r < 1e-8 {
            return;
        }
        let t = latitude(self.virtual_y(v)).sin() / r;
        if t.abs() > 1. {
            return;
        }
        // sin(lat + offset) has two solutions. The principal one alone
        // mirrors the camera 180 degrees when the pointer is beyond a pole.
        let offset = north.atan2(z);
        let a = t.asin();
        let k = self.curvature();
        let old_lat = latitude(self.virtual_y(self.y));
        let mut closest = f64::INFINITY;
        let mut next = None;
        for lat in [a - offset, PI.copysign(a) - a - offset] {
            let lat = (lat + PI).rem_euclid(TAU) - PI;
            if lat.abs() >= PI * 0.5 {
                continue;
            }
            let (s, c) = lat.sin_cos();
            let dl = east.atan2(c * z - s * north) / TAU;
            if dl.abs() > 0.5 * k {
                continue;
            }
            let x = (u - dl / k).rem_euclid(1.);
            let dx = (x - self.x + 0.5).rem_euclid(1.) - 0.5;
            // If the continuous branch leaves the allowed latitude range,
            // let the anchor drift instead of snapping to the opposite meridian.
            let distance = (lat - old_lat).hypot(dx * TAU);
            if dx.abs() < 0.25 && distance < closest {
                closest = distance;
                next = Some((x, (0.5 + (ordinate(lat) - 0.5) / k).clamp(0., 1.)));
            }
        }
        if let Some((x, y)) = next {
            self.x = x;
            self.y = y;
        }
    }
    /// Like Mapbox GL JS's globe pan, use screen motion in the map's
    /// bearing frame. Solving for a pinned longitude is singular at a pole.
    pub(crate) fn pan_globe(&mut self, [x, y]: [f64; 2], dx: f64, dy: f64) {
        if dx == 0. && dy == 0. {
            return;
        }
        let k = self.curvature();
        let radius = self.radius();
        let lat = latitude(self.virtual_y(self.y));
        let (s, c) = self.angle.sin_cos();
        let east = c * dx + s * dy;
        let south = c * dy - s * dx;

        // A latitude circle shrinks towards the pole. Limit compensation
        // to 2x and ease back to the centre scale at the silhouette.
        let gain = |cos: f64| 1. / cos.max(0.5);
        let mut horizontal = gain(lat.cos());
        if let Some([a, n, up]) = self.ray(x, y) {
            let cos = a.hypot(lat.cos() * up - lat.sin() * n);
            let facing =
                self.pitch.cos() * up - self.pitch.sin() * (c * n - s * a) + self.perspective() * (up - 1.);
            horizontal += (gain(cos) - horizontal) * (facing * 3.).clamp(0., 1.);
        }
        // Integrate latitude in radians, including when leaving the polar
        // limit. A coalesced vertical drag must not stick at that limit.
        let limit = latitude(self.virtual_y(0.));
        let next_lat = (lat + south / radius).clamp(-limit, limit);
        let mut du = -east * horizontal / (TAU * radius * k);
        let mut dv = (ordinate(next_lat) - self.virtual_y(self.y)) / k;
        if k < 1. {
            // Match the pitched Mercator camera continuously at zoom six.
            let plane = Self { globe: false, ..*self };
            let a = plane.ground(x - dx, y - dy);
            let b = plane.ground(x, y);
            du = k * du + (1. - k) * (a[0] - b[0]) / self.world();
            dv = k * dv + (1. - k) * (a[1] - b[1]) / self.world();
        }
        self.x = (self.x + du).rem_euclid(1.);
        self.y = (self.y + dv).clamp(0., 1.);
    }
}
#[test]
fn zoom_across_either_pole_keeps_the_nearby_camera_branch() {
    for sign in [-1., 1.] {
        for longitude in [180., 177., -176.] {
            let mut c = Camera::new([0., sign * 70.], 2., 0, 15);
            let target = Camera::new([longitude, sign * 65.], 2., 0, 15);
            let [x, y] = c
                .project_globe(Key(0, 0, 0), [(target.x * 512.) as f32, (target.y * 512.) as f32])
                .unwrap()
                .map(f64::from);
            for _ in 0..42 {
                let old = c.x;
                c.zoom(0.1, x, y);
                assert!(((c.x - old + 0.5).rem_euclid(1.) - 0.5).abs() < 0.1, "{c:?}");
                assert!(c.center()[1] * sign > 60.);
            }
        }
    }
}

#[test]
fn overlay_mask_tracks_the_pitched_horizon() {
    for (z, pitch) in [(2., 0.), (3.6, 1.1), (4., 1.3)] {
        let mut c = Camera::new([0., 20.], z, 0, 15);
        c.tilt = pitch;
        c.update_projection();
        let coverage = c.globe_mask(2.);
        for y in (0..c.h).step_by(7) {
            for x in (0..c.w).step_by(7) {
                let p = [x as f64 + 0.5, y as f64 + 0.5];
                assert_eq!(coverage(p) > 0., c.ray(p[0], p[1]).is_some());
            }
        }
        assert_eq!(coverage([640., 400.]), 1.);
    }
}

#[test]
fn inverse() {
    let mut c = Camera::new([178., -32.], 2., 0, 15);
    c.angle = 0.77;
    let pt = c.project_globe(Key(0, 0, 0), [5., 310.]).unwrap();
    let [x, y] = c.globe_at(pt[0] as f64, pt[1] as f64).unwrap();
    assert!((x * 512. - 5.).abs() < 1e-4);
    assert!(((0.5 - y.tan().asinh() / TAU) * 512. - 310.).abs() < 1e-4);
    assert!(c.globe_at(0., 0.).is_none());
}

#[test]
fn pick_beyond_tile_pyramid() {
    for (lat, v) in [(82., -0.15), (-82., 1.15)] {
        let c = Camera::new([0., lat], 2., 0, 15);
        let [x, y] = c.project_globe(Key(0, 0, 0), [256., (v * 512.) as f32]).unwrap().map(f64::from);
        let [u, y_world] = c.world_at_globe(x, y).unwrap();
        assert!((u - 0.5).abs() < 1e-6 && (y_world - v).abs() < 1e-6);
        assert!(c.globe_at(x, y).is_none());
    }
}

#[test]
fn transition() {
    let mut c = Camera::new([0., 0.], 5., 0, 15);
    for (z, k) in [(5., 1.), (5.25, 0.84375), (5.5, 0.5), (5.75, 0.15625), (6., 0.)] {
        c.z = z;
        assert!((c.curvature() - k).abs() < 0.000002);
    }
}
