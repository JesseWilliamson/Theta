//! Orthographic camera and cached unit-sphere geometry. The flat Web Mercator camera
//! is independent: switching projections must not destroy its viewport.
use crate::world::{Mode, Part, Prepared, for_each_part};
use theta_geo::Coord;

pub(crate) type V3 = [f32; 3];
pub(crate) type Screen = [f32; 2];
pub(crate) const EARTH_RADIUS_M: f64 = 6_371_008.8;
pub(crate) const ALTITUDE_GAIN: f64 = 100.0;
const MAX_VERTICES: usize = 1_000_000;
const MIN_ZOOM: f32 = 0.65;
const MAX_ZOOM: f32 = 128.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GlobeCamera {
    center: V3,
    east: V3,
    north: V3,
    headroom: f32,
    pub(crate) zoom: f32,
}

impl Default for GlobeCamera {
    fn default() -> Self {
        Self::at([0.0, 15.0], 1.0)
    }
}

impl GlobeCamera {
    pub(crate) fn at(coord: Coord, zoom: f32) -> Self {
        let lon = (coord[0] as f32).to_radians();
        let lat = (coord[1] as f32).clamp(-90.0, 90.0).to_radians();
        let (slon, clon) = lon.sin_cos();
        let (slat, clat) = lat.sin_cos();
        Self {
            center: [clat * clon, clat * slon, slat],
            east: [-slon, clon, 0.0],
            north: [-slat * clon, -slat * slon, clat],
            headroom: 1.0,
            zoom: zoom.clamp(MIN_ZOOM, MAX_ZOOM),
        }
    }

    pub(crate) fn center(self) -> Coord {
        lon_lat(self.center)
    }

    pub(crate) fn radius(self, size: [f64; 2]) -> f32 {
        // At overview zoom, leave enough room for the tallest visible layer as well
        // as its marker ring. Higher deliberate zoom still fills the view normally.
        (((size[0].min(size[1]) as f32 * 0.5) - 32.0).max(22.0) / self.headroom) * self.zoom
    }

    pub(crate) fn set_height_headroom(&mut self, factor: f32) {
        self.headroom = factor.max(1.0);
    }

    pub(crate) fn reposition(&mut self, coord: Coord, zoom: f32) {
        *self = Self { headroom: self.headroom, ..Self::at(coord, zoom) };
    }

    pub(crate) fn overview(self) -> Self {
        Self { zoom: 1.0, ..self }
    }

    pub(crate) fn project(self, v: V3) -> V3 {
        [dot(v, self.east), -dot(v, self.north), dot(v, self.center)]
    }

    pub(crate) fn rotate(&mut self, dx: f64, dy: f64, size: [f64; 2]) {
        let center = self.center();
        let resolution = 180.0 / (std::f64::consts::PI * f64::from(self.radius(size)));
        let lon = (center[0] - dx * resolution / center[1].to_radians().cos().abs().max(0.25) + 180.0)
            .rem_euclid(360.0)
            - 180.0;
        let lat = (center[1] + dy * resolution).clamp(-89.5, 89.5);
        self.reposition([lon, lat], self.zoom);
    }

    pub(crate) fn pick_surface(self, p: [f64; 2], size: [f64; 2]) -> Option<Coord> {
        let r = f64::from(self.radius(size));
        let x = ((p[0] - size[0] * 0.5) / r) as f32;
        let y = ((size[1] * 0.5 - p[1]) / r) as f32;
        let z2 = 1.0 - x * x - y * y;
        if z2 < 0.0 {
            return None;
        }
        let z = z2.sqrt();
        Some(lon_lat(std::array::from_fn(|i| self.east[i] * x + self.north[i] * y + self.center[i] * z)))
    }

    pub(crate) fn zoom_by(&mut self, delta: f64, p: [f64; 2], size: [f64; 2]) {
        let before = self.pick_surface(p, size);
        self.zoom = (self.zoom * (delta as f32).clamp(-4.0, 4.0).exp2()).clamp(MIN_ZOOM, MAX_ZOOM);
        // Approximately preserve the point beneath an off-centre cursor. Sky pixels
        // have no location; near the poles the controls must not oversteer.
        if let (Some(before), Some(after)) = (before, self.pick_surface(p, size)) {
            let center = self.center();
            let dlon = (before[0] - after[0] + 180.0).rem_euclid(360.0) - 180.0;
            self.reposition(
                [center[0] + dlon, (center[1] + before[1] - after[1]).clamp(-89.5, 89.5)],
                self.zoom,
            );
        }
    }
}

pub(crate) fn direction(c: Coord) -> V3 {
    let (sin_lon, cos_lon) = (c[0] as f32).to_radians().sin_cos();
    let (sin_lat, cos_lat) = (c[1] as f32).to_radians().sin_cos();
    [cos_lat * cos_lon, cos_lat * sin_lon, sin_lat]
}

fn lon_lat(p: V3) -> Coord {
    [f64::from(p[1].atan2(p[0]).to_degrees()), f64::from(p[2].clamp(-1.0, 1.0).asin().to_degrees())]
}

/// Camera-space faces of a radial square prism. Width is relative to the globe
/// radius; altitude controls the radial extent, not screen-space vertical offset.
pub(crate) fn prism_faces(up: V3, height: f32, half: f32) -> [Option<[V3; 4]>; 5] {
    let cross =
        |a: V3, b: V3| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let guide = if up[1].abs() < 0.9 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] };
    let u = normalized(cross(up, guide));
    let w = normalized(cross(up, u));
    let signs = [[1.0, 1.0], [-1.0, 1.0], [-1.0, -1.0], [1.0, -1.0]];
    let ring =
        |alt: f32| signs.map(|[a, b]| std::array::from_fn(|k| up[k] * alt + (a * u[k] + b * w[k]) * half));
    let bottom = ring(1.0);
    let top = ring(height);
    let normals = [w, u.map(|p| -p), w.map(|p| -p), u];
    let mut faces = [None; 5];
    for (i, outward) in normals.into_iter().enumerate() {
        if outward[2] > 0.001 {
            let j = (i + 1) % 4;
            faces[i] = Some([bottom[i], bottom[j], top[j], top[i]]);
        }
    }
    if up[2] > 0.0 {
        faces[4] = Some(top);
    }
    faces
}

pub(crate) fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn interpolate(a: V3, b: V3, t: f32) -> V3 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn normalized(v: V3) -> V3 {
    let l = dot(v, v).sqrt();
    if l > 1e-9 { v.map(|x| x / l) } else { v }
}

fn spherical(a: V3, b: V3, span: f32, t: f32) -> V3 {
    if span < 0.01 {
        return normalized(interpolate(a, b, t));
    }
    let cosine = dot(a, b);
    let tangent = normalized(std::array::from_fn(|i| b[i] - a[i] * cosine));
    // An antipode has no unique shortest path. Pick a stable perpendicular axis.
    let tangent = if dot(tangent, tangent) < 0.1 {
        let pivot = if a[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
        let k = dot(a, pivot);
        normalized(std::array::from_fn(|i| pivot[i] - a[i] * k))
    } else {
        tangent
    };
    let (s, c) = (span * t).sin_cos();
    normalized(std::array::from_fn(|i| a[i] * c + tangent[i] * s))
}

/// End of a front-facing edge on the limb. Normalizing places it on the globe
/// silhouette, not at the interior of the original straight chord.
pub(crate) fn horizon(a: V3, b: V3) -> V3 {
    let t = a[2] / (a[2] - b[2]);
    let p = interpolate(a, b, t);
    let r = p[0].hypot(p[1]);
    if r > 1e-9 { [p[0] / r, p[1] / r, 0.0] } else { [a[0], a[1], 0.0] }
}

pub(crate) fn visible_segment(a: V3, b: V3) -> Option<(V3, V3)> {
    match (a[2] >= 0.0, b[2] >= 0.0) {
        (true, true) => Some((a, b)),
        (true, false) => Some((a, horizon(a, b))),
        (false, true) => Some((horizon(a, b), b)),
        _ => None,
    }
}

pub(crate) enum GlobeGeometry {
    Empty,
    Point(V3),
    Parts(Box<Parts>),
}

pub(crate) struct Parts {
    pub(crate) points: Vec<V3>,
    pub(crate) lines: Vec<Vec<V3>>,
}

#[derive(Default)]
pub(crate) struct GlobeData {
    /// Same index as the prepared features, preserving row events and layer styles.
    pub(crate) geometry: Vec<GlobeGeometry>,
    pub(crate) omitted: usize,
}

impl GlobeData {
    pub(crate) fn new(prepared: &Prepared, source: &[crate::MapFeature]) -> Self {
        if prepared.mode != Mode::Geographic {
            return Self::default();
        }
        let mut remaining = MAX_VERTICES;
        let mut omitted = 0;
        let geometry = prepared
            .features
            .iter()
            .map(|f| {
                // Preserve the real polar latitude rather than the flat map's 85° clamp.
                let src = &source[f.src].feature;
                let crs = theta_geo::guess_crs(src.srid, src.geometry.bbox());
                let unit = |position| {
                    theta_geo::to_lon_lat(position, crs)
                        .filter(|p| p[0].is_finite() && (-90.0..=90.0).contains(&p[1]))
                        .map(direction)
                };
                if let theta_geo::Geometry::Point(Some(c)) = src.geometry {
                    return unit(c).map_or(GlobeGeometry::Empty, GlobeGeometry::Point);
                }
                let mut parts = Parts { points: Vec::new(), lines: Vec::new() };
                for_each_part(&src.geometry, &mut |part| match part {
                    Part::Point(c) if remaining > 0 => {
                        if let Some(v) = unit(c) {
                            parts.points.push(v);
                            remaining -= 1;
                        }
                    }
                    Part::Line(line) => {
                        if let Some(v) = line_path(line, &mut remaining, unit) {
                            parts.lines.push(v);
                        } else {
                            omitted += 1;
                        }
                    }
                    Part::Polygon(rings) => {
                        for line in rings {
                            if let Some(v) = line_path(line, &mut remaining, unit) {
                                parts.lines.push(v);
                            } else {
                                omitted += 1;
                            }
                        }
                    }
                    Part::Point(_) => omitted += 1,
                });
                if parts.lines.is_empty() && parts.points.is_empty() {
                    GlobeGeometry::Empty
                } else {
                    GlobeGeometry::Parts(Box::new(parts))
                }
            })
            .collect();
        Self { geometry, omitted }
    }
}

fn line_path(coords: &[Coord], remaining: &mut usize, unit: impl Fn(Coord) -> Option<V3>) -> Option<Vec<V3>> {
    let last = *coords.last()?;
    let stride = coords.len().div_ceil(4096).max(1);
    let limit = (*remaining).min(16_384);
    if limit < 2 {
        return None;
    }
    let mut v = Vec::with_capacity(coords.len().min(limit).min(4096));
    let mut src = coords.iter().take(coords.len() - 1).step_by(stride).copied().chain([last]);
    let mut a = unit(src.next()?)?;
    v.push(a);
    for b in src {
        let b = unit(b)?;
        let span = dot(a, b).clamp(-1.0, 1.0).acos();
        let steps = (span.to_degrees() / 3.0).ceil().max(1.0) as usize;
        if v.len() + steps > limit {
            // Don't paint a truncated beginning as though it were the full geometry.
            return None;
        }
        v.extend((1..steps).map(|i| spherical(a, b, span, i as f32 / steps as f32)));
        v.push(b);
        a = b;
    }
    *remaining -= v.len();
    Some(v)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Elevation {
    #[default]
    Surface,
    Altitude(usize, AltitudeScale),
    Bars(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AltitudeScale {
    Actual,
    Overview,
}

impl Elevation {
    pub(crate) fn column(&self) -> Option<usize> {
        match *self {
            Self::Surface => None,
            Self::Altitude(i, _) | Self::Bars(i) => Some(i),
        }
    }

    /// Real altitudes remain signed. Symbolic bars share one zero and positive maximum
    /// within the layer; null/non-positive bar values are ordinary surface markers.
    pub(crate) fn radius(&self, number: Option<f64>, max: f64) -> f32 {
        let Some(n) = number.filter(|n| n.is_finite()) else {
            return 1.0;
        };
        match *self {
            Self::Surface => 1.0,
            Self::Altitude(_, scale) => {
                let gain = if scale == AltitudeScale::Actual { 1.0 } else { ALTITUDE_GAIN };
                1.0 + (n * gain / EARTH_RADIUS_M).clamp(-0.12, 0.32) as f32
            }
            Self::Bars(_) if max > 0.0 => 1.0 + ((n / max).clamp(0.0, 1.0) * 0.27) as f32,
            Self::Bars(_) => 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_hides_the_other_half_and_round_trips_visible_locations() {
        let g = GlobeCamera::at([151.71, -32.92], 1.0);
        let size = [900.0, 600.0];
        let p = g.project(direction([154.0, -38.0]));
        let r = f64::from(g.radius(size));
        let out = g.pick_surface([450.0 + f64::from(p[0]) * r, 300.0 + f64::from(p[1]) * r], size).unwrap();
        assert!((out[0] - 154.0).abs() < 1e-4 && (out[1] + 38.0).abs() < 1e-4, "{out:?}");
        assert!(g.project(direction([-28.29, 32.92]))[2] < -0.999);
        assert_eq!(g.pick_surface([0.0, 0.0], size), None);
    }

    #[test]
    fn clips_dateline_and_limb_in_three_dimensions() {
        let view = GlobeCamera::at([180.0, 0.0], 1.0);
        let a = view.project(direction([179.0, 0.0]));
        let b = view.project(direction([-179.0, 0.0]));
        assert!(a[2] > 0.99 && b[2] > 0.99);
        assert!((a[0] - b[0]).abs() < 0.04);
        let a = view.project(direction([100.0, 10.0]));
        let b = view.project(direction([80.0, 10.0]));
        let (_, end) = visible_segment(a, b).unwrap();
        assert_eq!(end[2], 0.0);
        assert!((end[0].hypot(end[1]) - 1.0).abs() < 1e-6);
        assert!(visible_segment(b, b).is_none());
    }

    #[test]
    fn signed_altitudes_and_bars_use_different_scales() {
        let a = Elevation::Altitude(0, AltitudeScale::Overview);
        let b = Elevation::Bars(0);
        assert!(a.radius(Some(-430.0), 1000.0) < 1.0);
        assert!(a.radius(Some(2400.0), 1000.0) > 1.03);
        assert_eq!(a.radius(Some(f64::NAN), 1.0), 1.0);
        let actual = Elevation::Altitude(0, AltitudeScale::Actual);
        assert!(actual.radius(Some(2400.0), 1000.0) < 1.001);
        assert_eq!(b.radius(Some(-10.0), 100.0), 1.0);
        assert_eq!(b.radius(Some(100.0), 100.0), 1.27);
        assert!(b.radius(Some(40.0), 100.0) < b.radius(Some(80.0), 100.0));
    }

    #[test]
    fn height_overview_reserves_exact_space_and_keeps_camera_and_picking_in_sync() {
        let mut g = GlobeCamera::at([151.0, -33.0], 1.0);
        let size = [900.0, 600.0];
        let cap = Elevation::Bars(0).radius(Some(20.0), 20.0);
        g.set_height_headroom(cap);
        assert!((g.radius(size) * cap - 268.0).abs() < 1e-4);
        let old_radius = g.radius(size);
        g.rotate(10.0, 20.0, size);
        assert_eq!(g.radius(size), old_radius);
        let cursor = [450.0 + f64::from(old_radius) * 0.5, 300.0];
        let coord = g.pick_surface(cursor, size).unwrap();
        let p = g.project(direction(coord));
        assert!((p[0] - 0.5).abs() < 1e-6);
        g.zoom_by(1.0, cursor, size);
        assert!((g.radius(size) - old_radius * 2.0).abs() < 1e-4);
        g = g.overview();
        assert_eq!(g.radius(size), old_radius);
    }

    #[test]
    fn radial_bar_has_a_top_and_correctly_hidden_sides() {
        let straight_on = prism_faces([0.0, 0.0, 1.0], 1.2, 0.02);
        assert_eq!(straight_on.iter().flatten().count(), 1);
        assert!(straight_on[4].unwrap().iter().all(|p| p[2] == 1.2));
        let turned = prism_faces([0.6, 0.0, 0.8], 1.2, 0.02);
        assert!((2..=3).contains(&turned.iter().flatten().count()));
        assert!(turned[4].unwrap().iter().all(|p| p[0] > 0.61));
    }

    #[test]
    fn rotation_and_zoom_stay_bounded_at_the_poles() {
        let mut g = GlobeCamera::at([179.9, 80.0], 1.0);
        let size = [1000.0, 500.0];
        g.rotate(-1000.0, 10_000.0, size);
        let center = g.center();
        assert!(center[0].abs() <= 180.0 && center[1] < 90.0 && center[1] > 89.0);
        for _ in 0..10 {
            g.zoom_by(120.0, [500.0, 250.0], size);
        }
        assert_eq!(g.zoom, MAX_ZOOM);
    }
}

#[cfg(test)]
#[test]
fn native_preparation_preserves_polar_coordinates() {
    use theta_geo::{Feature, Geometry};
    let point = |pos, row| crate::MapFeature {
        feature: Feature::new(Geometry::Point(Some(pos)), Some(4326)),
        row,
        layer: 0,
        label: None,
        properties: vec![],
        values: vec![],
    };
    let source = [point([90.0, 89.7], 0), point([-100.0, -89.7], 1)];
    let flat = crate::world::prepare(&source);
    let globe = GlobeData::new(&flat, &source);
    assert_eq!(globe.geometry.len(), 2);
    let GlobeGeometry::Point(v) = globe.geometry[0] else { panic!("first point missing") };
    assert!((lon_lat(v)[1] - 89.7).abs() < 0.001);
    let GlobeGeometry::Point(v) = globe.geometry[1] else { panic!("second point missing") };
    assert!((lon_lat(v)[1] + 89.7).abs() < 0.001);
}

#[cfg(test)]
#[test]
#[ignore = "timing report; run with an optimized build"]
fn benchmark_prepare_and_rotate_100000_points() {
    use std::{hint::black_box, time::Instant};
    use theta_geo::{Feature, Geometry};
    let source: Vec<_> = (0..100000)
        .map(|i| crate::MapFeature {
            feature: Feature::new(
                Geometry::Point(Some([
                    (i * 337 % 360_000) as f64 / 1000.0 - 180.0,
                    (i * 173 % 179_999) as f64 / 1000.0 - 90.0,
                ])),
                Some(4326),
            ),
            row: i,
            layer: 0,
            label: None,
            properties: vec![],
            values: vec![],
        })
        .collect();
    let world = crate::world::prepare(&source);
    let now = Instant::now();
    let globe = GlobeData::new(&world, &source);
    let prep = now.elapsed();
    let now = Instant::now();
    for i in 0..120 {
        let cam = GlobeCamera::at([i as f64 * 3.0, 12.0], 1.5);
        let visible = globe
            .geometry
            .iter()
            .filter(|f| match f {
                GlobeGeometry::Point(v) => black_box(cam.project(*v))[2] > 0.0,
                _ => false,
            })
            .count();
        assert!((43000..57000).contains(&visible), "{visible}");
    }
    eprintln!(
        "100000 points, globe preparation {prep:?}; 120 camera projections/culls average {:?}",
        now.elapsed() / 120
    );
}
