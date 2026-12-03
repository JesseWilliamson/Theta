//! Arc geometry: great-circle paths between two lon/lat points (geographic data) and
//! bowed curves (planar data), plus the thinning that keeps an arc layer inside its budget.
//! Pure functions; the painter in `scene_extra.rs` and the deck.gl export share them.

use crate::world::{Prepared, lon_lat_to_world, world_to_lon_lat};
use std::collections::HashMap;
use theta_geo::{BBox, Coord, Geometry};

/// Angular step between samples of a great circle, radians (about 3 degrees).
const STEP_RAD: f64 = 0.05;
/// Fewest and most segments of one arc.
const MIN_SEGMENTS: usize = 6;
const MAX_SEGMENTS: usize = 96;

/// Great-circle distance in radians between two lon/lat points (haversine).
pub fn angular_distance(a: Coord, b: Coord) -> f64 {
    let (la, lb) = (a[1].to_radians(), b[1].to_radians());
    let dlon = (b[0] - a[0]).to_radians();
    let h = ((lb - la) / 2.0).sin().powi(2) + la.cos() * lb.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * h.sqrt().min(1.0).asin()
}

/// How many segments an arc over `angle` radians is cut into.
pub fn segments_for(angle: f64) -> usize {
    ((angle / STEP_RAD).ceil() as usize).clamp(MIN_SEGMENTS, MAX_SEGMENTS)
}

fn unit(c: Coord) -> [f64; 3] {
    let (lon, lat) = (c[0].to_radians(), c[1].to_radians());
    [lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin()]
}

/// The great-circle path from `a` to `b` (lon/lat degrees) in `segments` steps, `segments + 1`
/// points. Longitudes are continuous (they may leave -180..180) so an arc over the antimeridian
/// is one unbroken line instead of a stroke across the whole map.
pub fn great_circle(a: Coord, b: Coord, segments: usize) -> Vec<Coord> {
    let n = segments.max(1);
    let omega = angular_distance(a, b);
    let mut out = Vec::with_capacity(n + 1);
    out.push(a);
    if omega < 1e-9 {
        out.push(b);
        return out;
    }
    let (ua, ub) = (unit(a), unit(b));
    let so = omega.sin();
    let mut prev_lon = a[0];
    for i in 1..=n {
        let t = i as f64 / n as f64;
        let (ka, kb) = (((1.0 - t) * omega).sin() / so, (t * omega).sin() / so);
        let v = [ka * ua[0] + kb * ub[0], ka * ua[1] + kb * ub[1], ka * ua[2] + kb * ub[2]];
        let (mut lat, mut lon) = (v[2].clamp(-1.0, 1.0).asin().to_degrees(), v[1].atan2(v[0]).to_degrees());
        if i == n {
            // End exactly on `b` (the slerp is a hair off), on the turn the path reached.
            (lat, lon) = (b[1], b[0]);
        }
        // Move by whole turns until it is the nearest equivalent to the previous longitude.
        lon += ((prev_lon - lon) / 360.0).round() * 360.0;
        prev_lon = lon;
        out.push([lon, lat]);
    }
    out
}

/// A curve in planar space from `a` to `b`, bowed to one side by a quarter of its length, so
/// arcs between nearby points do not lie on top of straight lines.
pub fn planar_arc(a: Coord, b: Coord, segments: usize) -> Vec<Coord> {
    let n = segments.max(2);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let ctrl = [(a[0] + b[0]) / 2.0 - dy * 0.25, (a[1] + b[1]) / 2.0 + dx * 0.25];
    (0..=n)
        .map(|i| {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            [u * u * a[0] + 2.0 * u * t * ctrl[0] + t * t * b[0], u * u * a[1] + 2.0 * u * t * ctrl[1] + t * t * b[1]]
        })
        .collect()
}

/// The path of an arc between two world points, in world coordinates.
pub fn world_path(geographic: bool, o: Coord, d: Coord, segments: Option<usize>) -> Vec<Coord> {
    if geographic {
        let (a, b) = (world_to_lon_lat(o), world_to_lon_lat(d));
        let n = segments.unwrap_or_else(|| segments_for(angular_distance(a, b)));
        great_circle(a, b, n).into_iter().map(lon_lat_to_world).collect()
    } else {
        planar_arc(o, d, segments.unwrap_or(32))
    }
}

/// A conservative world bounding box of an arc, from a coarse sampling.
pub fn world_bbox(geographic: bool, o: Coord, d: Coord) -> BBox {
    let mut lo = [f64::MAX; 2];
    let mut hi = [f64::MIN; 2];
    for p in world_path(geographic, o, d, Some(8)) {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    let pad = ((hi[0] - lo[0]).max(hi[1] - lo[1])) * 0.02;
    BBox { min: [lo[0] - pad, lo[1] - pad], max: [hi[0] + pad, hi[1] + pad] }
}

/// First and last vertex of a line geometry (`None` for anything else).
pub fn first_last(g: &Geometry) -> Option<(Coord, Coord)> {
    match g {
        Geometry::LineString(l) => Some((*l.first()?, *l.last()?)),
        Geometry::MultiLineString(ls) => {
            let first = *ls.iter().find_map(|l| l.first())?;
            let last = *ls.iter().rev().find_map(|l| l.last())?;
            Some((first, last))
        }
        _ => None,
    }
}

/// The first vertex of any geometry.
pub fn first_vertex(g: &Geometry) -> Option<Coord> {
    match g {
        Geometry::Point(p) => *p,
        Geometry::MultiPoint(ps) => ps.first().copied(),
        Geometry::LineString(l) => l.first().copied(),
        Geometry::MultiLineString(ls) => ls.iter().find_map(|l| l.first().copied()),
        Geometry::Polygon(r) => r.first().and_then(|r| r.first().copied()),
        Geometry::MultiPolygon(ps) => ps.iter().find_map(|p| p.first().and_then(|r| r.first().copied())),
        Geometry::GeometryCollection(gs) => gs.iter().find_map(first_vertex),
    }
}

/// One arc: where it starts and ends in world coordinates, and the box it can occupy.
#[derive(Clone, Debug, PartialEq)]
pub struct ArcItem {
    /// Index of the prepared feature (colour, width and hover come from it).
    pub id: u32,
    /// Origin.
    pub o: Coord,
    /// Destination.
    pub d: Coord,
    /// World box of the path.
    pub bbox: BBox,
}

/// Endpoints of the arcs of `layer`: the layer's own geometry is the origin; the destination is
/// the same row's geometry in layer `dest`, or the last vertex of a line when there is none.
pub fn endpoints(prep: &Prepared, layer: usize, dest: Option<usize>, geographic: bool) -> Vec<ArcItem> {
    let dest = dest.filter(|d| *d != layer);
    let dest_by_row: HashMap<usize, Coord> = dest
        .map(|dl| {
            prep.features
                .iter()
                .filter(|f| f.layer == dl)
                .filter_map(|f| first_vertex(&f.geom).map(|c| (f.row, c)))
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    for (id, f) in prep.features.iter().enumerate() {
        if f.layer != layer {
            continue;
        }
        let ends = if dest.is_some() {
            first_vertex(&f.geom).zip(dest_by_row.get(&f.row).copied())
        } else {
            first_last(&f.geom)
        };
        let Some((o, d)) = ends else { continue };
        if o == d {
            continue;
        }
        out.push(ArcItem { id: id as u32, o, d, bbox: world_bbox(geographic, o, d) });
    }
    out
}

/// Most arcs (or labels) drawn at once: an eighth of the point budget, because one arc costs
/// dozens of vertices and a label a shaped line of text. `keep_every` lifts the limit.
pub fn budget(point_budget: usize, keep_every: bool) -> usize {
    if keep_every { usize::MAX } else { (point_budget / 8).max(250) }
}

/// Keep at most `limit` of `items`, evenly spread over the list (so the survivors do not
/// depend on the pan position beyond which items are in view).
pub fn thin<T: Copy>(items: &[T], limit: usize) -> Vec<T> {
    if items.len() <= limit || limit == 0 {
        return if limit == 0 { Vec::new() } else { items.to_vec() };
    }
    let step = items.len() as f64 / limit as f64;
    (0..limit).map(|i| items[(i as f64 * step) as usize]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_of_a_quarter_circle() {
        let d = angular_distance([0.0, 0.0], [90.0, 0.0]);
        assert!((d - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
        assert!(angular_distance([10.0, 20.0], [10.0, 20.0]) < 1e-12);
    }

    #[test]
    fn great_circle_starts_and_ends_at_the_points_and_stays_on_the_sphere() {
        let (a, b) = ([-0.12, 51.5], [139.7, 35.7]); // London to Tokyo
        let p = great_circle(a, b, 40);
        assert_eq!(p.len(), 41);
        assert_eq!(p[0], a);
        assert!((p[40][0] - b[0]).abs() < 1e-6 && (p[40][1] - b[1]).abs() < 1e-6);
        // Over the pole, not along the parallels: the path goes further north than both ends.
        let max_lat = p.iter().map(|c| c[1]).fold(f64::MIN, f64::max);
        assert!(max_lat > 60.0, "{max_lat}");
        // Every sample is the same distance-sum from the ends: a point on the great circle.
        let total = angular_distance(a, b);
        for c in &p {
            let s = angular_distance(a, *c) + angular_distance(*c, b);
            assert!((s - total).abs() < 1e-6);
        }
    }

    #[test]
    fn arc_over_the_antimeridian_is_continuous() {
        let p = great_circle([170.0, 10.0], [-170.0, 20.0], 20);
        for w in p.windows(2) {
            assert!((w[1][0] - w[0][0]).abs() < 30.0, "{w:?}");
        }
        let last = p.last().unwrap();
        assert!((last[0] - 190.0).abs() < 1e-6, "ends on the same turn: {last:?}");
    }

    #[test]
    fn identical_endpoints_give_a_degenerate_two_point_path() {
        let p = great_circle([5.0, 5.0], [5.0, 5.0], 12);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn segment_count_grows_with_distance_and_is_bounded() {
        assert_eq!(segments_for(0.0), MIN_SEGMENTS);
        assert!(segments_for(1.0) > segments_for(0.3));
        assert_eq!(segments_for(10.0), MAX_SEGMENTS);
    }

    #[test]
    fn planar_arc_is_bowed_and_keeps_its_ends() {
        let p = planar_arc([0.0, 0.0], [10.0, 0.0], 10);
        assert_eq!(p[0], [0.0, 0.0]);
        assert_eq!(p[10], [10.0, 0.0]);
        assert!(p[5][1] > 0.5, "bowed to one side: {:?}", p[5]);
    }

    #[test]
    fn bbox_covers_the_path() {
        let (o, d) = (lon_lat_to_world([-0.12, 51.5]), lon_lat_to_world([139.7, 35.7]));
        let b = world_bbox(true, o, d);
        for p in world_path(true, o, d, None) {
            assert!(p[0] >= b.min[0] - 1e-3 && p[0] <= b.max[0] + 1e-3);
            assert!(p[1] >= b.min[1] - 1e-3 && p[1] <= b.max[1] + 1e-3, "{p:?} {b:?}");
        }
    }

    #[test]
    fn first_and_last_vertex_of_lines() {
        let l = Geometry::LineString(vec![[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]]);
        assert_eq!(first_last(&l), Some(([1.0, 2.0], [5.0, 6.0])));
        let m = Geometry::MultiLineString(vec![vec![[0.0, 0.0], [1.0, 1.0]], vec![[2.0, 2.0], [9.0, 9.0]]]);
        assert_eq!(first_last(&m), Some(([0.0, 0.0], [9.0, 9.0])));
        assert_eq!(first_last(&Geometry::Point(Some([1.0, 1.0]))), None);
        assert_eq!(first_vertex(&Geometry::Point(Some([7.0, 8.0]))), Some([7.0, 8.0]));
    }

    #[test]
    fn budget_and_thinning() {
        assert_eq!(budget(20_000, false), 2_500);
        assert_eq!(budget(500, false), 250);
        assert_eq!(budget(500, true), usize::MAX);
        let v: Vec<usize> = (0..1000).collect();
        let t = thin(&v, 100);
        assert_eq!(t.len(), 100);
        assert_eq!(t[0], 0);
        assert!(t.windows(2).all(|w| w[1] > w[0]));
        assert_eq!(thin(&v, 5000).len(), 1000);
        assert!(thin(&v, 0).is_empty());
    }
}
