//! Project query results with Meridian’s native camera. Keep Cartesian coordinates for unknown CRSs.
use crate::world::{Mode, lon_lat_to_world, world_bbox_to_lon_lat};
use meridian_map::Camera as Native;
use theta_geo::{BBox, Coord, PlanarView};

/// Pixels per world unit transform: `screen = half + (world - center) * scale`, with the
/// y scale negative in planar mode (world y is up there).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Viewport centre in pixels.
    pub half: [f64; 2],
    /// World coordinate at the viewport centre.
    pub center: Coord,
    /// Pixels per world unit on x and y.
    pub scale: [f64; 2],
    // sin bearing, cos bearing, cos pitch, perspective slope.
    orientation: [f64; 4],
}

impl Transform {
    pub fn linear(center: Coord, half: Coord, scale: Coord) -> Self {
        Self { center, half, scale, orientation: [0., 1., 1., 0.] }
    }
    /// Choose the nearest copy at draw time. Planar coordinates never wrap.
    pub fn nearest(self, mut point: Coord) -> Coord {
        if self.scale[1] > 0. {
            point[0] += (self.center[0] - point[0]).round();
        }
        point
    }
    pub fn axis_aligned(&self) -> bool {
        self.orientation == [0., 1., 1., 0.]
    }
    pub fn apply(&self, w: Coord) -> Coord {
        let [s, c, cp, slope] = self.orientation;
        let x = (w[0] - self.center[0]) * self.scale[0];
        let y = (w[1] - self.center[1]) * self.scale[1];
        let b = s * x + c * y;
        let k = (1. - b * slope).max(0.001);
        [self.half[0] + (c * x - s * y) / k, self.half[1] + cp * b / k]
    }
    pub fn invert(&self, p: Coord) -> Coord {
        let [s, c, cp, slope] = self.orientation;
        let x = p[0] - self.half[0];
        let y = p[1] - self.half[1];
        let k = (cp + y * slope).max(0.1);
        [
            self.center[0] + (c * x * cp + s * y) / (self.scale[0] * k),
            self.center[1] + (c * y - s * x * cp) / (self.scale[1] * k),
        ]
    }
    pub fn world_rect(&self, size: Coord, margin: f64) -> BBox {
        let mut b = BBox { min: self.center, max: self.center };
        for x in [-margin, size[0] + margin] {
            for y in [-margin, size[1] + margin] {
                let p = self.invert([x, y]);
                b = b.union(BBox { min: p, max: p });
            }
        }
        b
    }
    /// Integer detail level for simplification caching: `floor(log2(pixels per unit))`.
    pub fn lod_level(&self) -> i32 {
        self.scale[0].abs().log2().floor() as i32
    }
}

/// The map camera in either mode.
#[derive(Clone, Copy, Debug)]
pub enum Camera {
    /// Slippy-map camera.
    Geo(Native),
    /// Planar camera.
    Planar(PlanarView),
}

pub(crate) const FIT_PADDING: f64 = 40.0;

impl Camera {
    pub fn geo(center: Coord, level: f64, size: Coord) -> Self {
        let mut camera = Camera::Geo(Native::new(center, level, 0, 15));
        camera.set_size(size);
        camera
    }

    fn fit_geo(bounds: BBox, size: Coord, pad: f64) -> Self {
        let x = bounds.center()[0];
        let a = lon_lat_to_world(bounds.min)[1];
        let b = lon_lat_to_world(bounds.max)[1];
        let center = [x, crate::world::frac_to_lat((a + b) * 0.5)];
        let fit = |size: f64, span: f64| ((size - 2. * pad).max(1.) / (span * 512.)).log2();
        let zoom = fit(size[0], bounds.width() / 360.).min(fit(size[1], (b - a).abs()));
        let z = if zoom.is_finite() { zoom.clamp(2., 17.) } else { 14. };
        Self::geo(center, z, size)
    }

    /// A camera for `mode` showing `bbox` (world coordinates).
    pub fn fit(mode: Mode, bbox: Option<BBox>, size: [f64; 2]) -> Camera {
        Camera::fit_padded(mode, bbox, size, FIT_PADDING)
    }

    /// Like [`Camera::fit`] with explicit padding.
    pub fn fit_padded(mode: Mode, bbox: Option<BBox>, size: [f64; 2], pad: f64) -> Camera {
        match (mode, bbox) {
            (Mode::Geographic, Some(b)) => Self::fit_geo(world_bbox_to_lon_lat(b), size, pad),
            (Mode::Geographic, None) => Self::geo([151.211, -33.862], 2., size),
            (Mode::Planar, Some(b)) => Camera::Planar(PlanarView::fit(b, size, pad)),
            (Mode::Planar, None) => {
                Camera::Planar(PlanarView { center: [0.0, 0.0], units_per_px: 1.0, size })
            }
        }
    }

    /// A camera showing the union of `boxes` (world coordinates). Unlike fitting their union box,
    /// geographic data is framed along the shortest longitude arc, so features at lon 179 and
    /// -179 are centred on the antimeridian instead of spread over the whole world.
    pub fn fit_boxes(
        mode: Mode,
        boxes: impl Iterator<Item = BBox> + Clone,
        size: [f64; 2],
        pad: f64,
    ) -> Camera {
        let Some(union) = boxes.clone().reduce(BBox::union) else {
            return Camera::fit_padded(mode, None, size, pad);
        };
        if mode == Mode::Planar {
            return Camera::fit_padded(mode, Some(union), size, pad);
        }
        let mut ll = world_bbox_to_lon_lat(union);
        let arc = theta_geo::min_lon_arc(boxes.map(|b| [b.min[0] * 360.0 - 180.0, b.max[0] * 360.0 - 180.0]));
        if let Some([west, east]) = arc {
            ll.min[0] = west;
            ll.max[0] = east;
        }
        Self::fit_geo(ll, size, pad)
    }

    /// Viewport size in pixels.
    pub fn size(&self) -> [f64; 2] {
        match self {
            Camera::Geo(v) => [v.w as f64, v.h as f64],
            Camera::Planar(v) => v.size,
        }
    }

    /// Change the viewport size, keeping centre and zoom.
    pub fn set_size(&mut self, size: [f64; 2]) {
        match self {
            Camera::Geo(v) => {
                v.w = size[0].round().max(1.) as u32;
                v.h = size[1].round().max(1.) as u32;
            }
            Camera::Planar(v) => v.size = size,
        }
    }

    /// The bulk transform for the current state.
    pub fn transform(&self) -> Transform {
        match self {
            Camera::Geo(v) => {
                let (s, c) = v.angle.sin_cos();
                Transform {
                    center: [v.x, v.y],
                    half: self.size().map(|d| d / 2.),
                    scale: [v.world(); 2],
                    orientation: [s, c, v.pitch.cos(), v.pitch.sin() * v.lens()],
                }
            }
            Camera::Planar(v) => {
                let s = 1.0 / v.units_per_px;
                Transform::linear(v.center, self.size().map(|d| d / 2.), [s, -s])
            }
        }
    }

    /// Zoom as a log2 level (geographic: the map zoom; planar: `log2(px per unit)`).
    pub fn level(&self) -> f64 {
        match self {
            Camera::Geo(v) => v.z,
            Camera::Planar(v) => (1.0 / v.units_per_px).log2(),
        }
    }

    /// Drag the content by a screen delta.
    pub fn pan_by(&mut self, dx: f64, dy: f64) {
        match self {
            Camera::Geo(v) => v.pan(dx, dy),
            Camera::Planar(v) => v.pan_by(dx, dy),
        }
    }

    /// Zoom by `delta` levels (positive zooms in) keeping the point under `anchor` fixed.
    pub fn zoom_around(&mut self, anchor: [f64; 2], delta: f64) {
        match self {
            Camera::Geo(v) => v.zoom(delta, anchor[0], anchor[1]),
            Camera::Planar(v) => v.zoom_around(anchor, delta.exp2()),
        }
    }

    /// Allowed zoom range in levels; the lower end keeps the world from repeating.
    pub fn level_limits(&self) -> (f64, f64) {
        match self {
            Camera::Geo(_) => (1., 22.),
            Camera::Planar(_) => (-40.0, 40.0),
        }
    }

    /// Move the viewport centre to world coordinate `target` (instantly).
    pub fn center_on(&mut self, target: Coord) {
        match self {
            Camera::Geo(v) => {
                v.x = target[0].rem_euclid(1.);
                v.y = target[1].clamp(0., 1.);
            }
            Camera::Planar(v) => v.center = target,
        }
    }

    /// Screen pixels to a coordinate in the data's own space: lon/lat for geographic
    /// cameras (wrapped), world units for planar.
    pub fn unproject(&self, s: [f64; 2]) -> Coord {
        match self {
            Camera::Geo(v) => v.at(s[0], s[1]),
            Camera::Planar(v) => v.unproject(s),
        }
    }

    /// Screen position of a coordinate in the data's own space.
    pub fn project(&self, c: Coord) -> [f64; 2] {
        match self {
            Camera::Geo(v) => {
                let mut w = crate::world::geographic_world(c);
                if v.globe {
                    return crate::projection::Surface::new(*v).project(w).unwrap_or([f64::NAN; 2]);
                }
                w[0] += (v.x - w[0]).round();
                self.transform().apply(w)
            }
            Camera::Planar(v) => v.project(c),
        }
    }

    /// Ground metres per pixel, for the scale bar (None in planar mode).
    pub fn meters_per_pixel(&self) -> Option<f64> {
        match self {
            Camera::Geo(v) => Some(1. / v.metres()),
            Camera::Planar(_) => None,
        }
    }

    /// Mode of this camera.
    pub fn mode(&self) -> Mode {
        match self {
            Camera::Geo(_) => Mode::Geographic,
            Camera::Planar(_) => Mode::Planar,
        }
    }

    /// World coordinate at the centre.
    pub fn center_world(&self) -> Coord {
        self.transform().center
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_matches_map_view() {
        let cam = Camera::geo([16.37, 48.2], 9.3, [900.0, 500.0]);
        let t = cam.transform();
        for p in [[16.5, 48.3], [15.0, 47.0]] {
            let a = t.apply(lon_lat_to_world(p));
            let b = cam.project(p);
            assert!((a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5);
        }
    }

    #[test]
    fn transform_matches_planar_view() {
        let cam =
            Camera::Planar(PlanarView { center: [500.0, 200.0], units_per_px: 2.5, size: [800.0, 400.0] });
        let t = cam.transform();
        for p in [[100.0, 50.0], [900.0, 300.0]] {
            let a = t.apply(p);
            let b = cam.project(p);
            assert!((a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9);
        }
        let back = t.invert(t.apply([123.0, 456.0]));
        assert!((back[0] - 123.0).abs() < 1e-9 && (back[1] - 456.0).abs() < 1e-9);
    }

    #[test]
    fn tilted_projection_matches_native_ground() {
        let mut native = Native::new([151.21, -33.86], 15., 0, 15);
        native.rotate(30., -110.);
        let cam = Camera::Geo(native);
        for p in [[0., 50.], [300., 400.], [740., 650.]] {
            let world = lon_lat_to_world(native.at(p[0], p[1]));
            let screen = cam.transform().apply(world);
            assert!((screen[0] - p[0]).hypot(screen[1] - p[1]) < 1e-6);
            assert!(cam.transform().world_rect(cam.size(), 0.).intersects(&BBox { min: world, max: world }));
        }
    }

    #[test]
    fn fit_boxes_frames_the_short_arc() {
        let at = |lon: f64| {
            let w = lon_lat_to_world([lon, 11.0]);
            BBox { min: w, max: w }
        };
        let cam =
            Camera::fit_boxes(Mode::Geographic, [at(179.0), at(-179.0)].into_iter(), [900.0, 420.0], 40.0);
        let Camera::Geo(v) = cam else { panic!("geographic") };
        assert!((v.center()[0].abs() - 180.0).abs() < 1e-9, "{:?}", v.center());
        let (a, b) = (cam.project([179.0, 11.0]), cam.project([-179.0, 11.0]));
        assert!(a[0] > 0.0 && b[0] < 900.0 && (b[0] - a[0] - 820.0).abs() < 1e-6, "{a:?} {b:?}");
        // The plain union would have been the whole world on the other side: shown whole, far
        // further out than the short-arc camera.
        let wide = Camera::fit(Mode::Geographic, Some(at(179.0).union(at(-179.0))), [900.0, 420.0]);
        assert!(wide.level() < cam.level() - 4.0, "{} vs {}", wide.level(), cam.level());
        assert!(matches!(wide,Camera::Geo(v) if v.globe));
    }

    #[test]
    fn center_on_moves_target_to_middle() {
        for mut cam in [
            Camera::geo([0.0, 0.0], 6.0, [800.0, 600.0]),
            Camera::Planar(PlanarView { center: [0.0, 0.0], units_per_px: 2.0, size: [800.0, 600.0] }),
        ] {
            let target = match cam {
                Camera::Geo(_) => lon_lat_to_world([4.0, 3.0]),
                Camera::Planar(_) => [120.0, -80.0],
            };
            cam.center_on(target);
            let c = cam.center_world();
            assert!((c[0] - target[0]).abs() < 1e-7 * target[0].abs().max(1.0), "{c:?} vs {target:?}");
            assert!((c[1] - target[1]).abs() < 1e-7 * target[1].abs().max(1.0), "{c:?} vs {target:?}");
        }
    }

    #[test]
    fn world_rect_covers_viewport() {
        let cam = Camera::Planar(PlanarView { center: [0.0, 0.0], units_per_px: 1.0, size: [100.0, 50.0] });
        let r = cam.transform().world_rect([100.0, 50.0], 10.0);
        assert_eq!(r.min, [-60.0, -35.0]);
        assert_eq!(r.max, [60.0, 35.0]);
    }

    #[test]
    fn lod_level_is_floor_log2_scale() {
        let cam = Camera::geo([0.0, 0.0], 3.7, [10.0, 10.0]);
        assert_eq!(cam.transform().lod_level(), 9 + 3);
    }
}
