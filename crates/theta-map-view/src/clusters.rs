//! Group in flat world space before assigning tile ownership. Each coarser
//! level merges whole children using their point counts as weights.
use crate::agg::PointSet;
use crate::tiler::Buckets;
use std::collections::BTreeMap;
use std::sync::Arc;
use theta_geo::Coord;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cluster {
    pub xy: Coord,
    pub count: u32,
    pub feature: u32,
    pub expansion_scale: f64,
    // Keep using the source dot radius. Growing count badges must not pull
    // distant dots into a cluster.
    radius: f64,
}

pub struct ClusterTiles {
    pub groups: Arc<Vec<Cluster>>,
    pub tiles: Buckets,
}

// For equal dots of radius r, the intersection area divided by pi*r²
// is 2*(acos(x) - x*sqrt(1-x²))/pi, where x = distance/(2*r).
pub fn distance_factor(percent: f32) -> f64 {
    if percent >= 100. {
        return 0.;
    }
    if percent <= 0. {
        return 2.;
    }
    let (mut lo, mut hi) = (0_f64, 1_f64);
    for _ in 0..32 {
        let x = lo.midpoint(hi);
        let fraction = 2. * (x.acos() - x * (1. - x * x).sqrt()) / std::f64::consts::PI;
        if fraction > f64::from(percent) / 100. {
            lo = x;
        } else {
            hi = x;
        }
    }
    lo + hi
}

struct Overlap {
    fraction: f64,
    factor: f64,
}

impl Overlap {
    fn new(percent: f32) -> Self {
        Self { fraction: f64::from(percent) / 100., factor: distance_factor(percent) }
    }

    fn enough(&self, a: f64, b: f64, d2: f64) -> bool {
        if a == b {
            return d2 <= (a * self.factor).powi(2);
        }
        if d2 <= (a - b).powi(2) {
            return true;
        }
        if d2 >= (a + b).powi(2) {
            return false;
        }
        // Sum the two circular segments for field-sized markers.
        let d = d2.sqrt();
        let segment = |r: f64, s: f64| {
            let u = ((d2 + r * r - s * s) / (2. * d * r)).clamp(-1., 1.);
            r * r * (u.acos() - u * (1. - u * u).sqrt())
        };
        segment(a, b) + segment(b, a) >= self.fraction * std::f64::consts::PI * a.min(b).powi(2)
    }
}

#[derive(Default)]
pub struct Pyramid {
    // Whole octaves only. A fractional zoom uses the next finer level and
    // never feeds back into the hierarchy, regardless of zoom direction.
    levels: BTreeMap<i32, Arc<Vec<Cluster>>>,
}

impl Pyramid {
    pub fn query(
        &mut self,
        points: &PointSet,
        radii: &[f32],
        scale: f64,
        wrap: bool,
        overlap: f32,
        cancel: &dyn Fn() -> bool,
    ) -> Option<ClusterTiles> {
        let rule = Overlap::new(overlap);
        let finer = scale.log2().ceil() as i32;
        // At geographic zoom 14 show original features. Planar coordinates
        // use a root fitted to the dataset, independent of its units.
        let top = if wrap {
            9 + 14
        } else {
            let bounds =
                points.xy.iter().map(|&p| theta_geo::BBox { min: p, max: p }).reduce(theta_geo::BBox::union);
            (512. / crate::tiler::TileSpace::planar(bounds).size).log2().ceil() as i32 + 14
        };
        let target = finer.min(top);
        let (start, mut groups) = if let Some((&level, v)) = self.levels.range(target..).next() {
            (level, v.clone())
        } else {
            let leaves = points
                .xy
                .iter()
                .zip(&points.feat)
                .map(|(&xy, &feature)| Cluster {
                    xy,
                    feature,
                    count: 1,
                    expansion_scale: f64::INFINITY,
                    radius: f64::from(radii[feature as usize]),
                })
                .collect();
            (top, Arc::new(leaves))
        };
        for level in (target..start).rev() {
            let px = f64::from(level).exp2();
            groups = merge(groups, px, px * 2., wrap, &rule, cancel)?;
            self.levels.insert(level, groups.clone());
            // Bound retained snapshots even for millions of isolated points.
            let limit = points.xy.len().saturating_mul(2).max(1024);
            while self.levels.values().map(|v| v.len()).sum::<usize>() > limit {
                let lo = *self.levels.first_key_value()?.0;
                let hi = *self.levels.last_key_value()?.0;
                self.levels.remove(&if level - lo > hi - level { lo } else { hi });
            }
        }
        let upper = f64::from(target).exp2();
        if scale < upper {
            groups = merge(groups, scale, upper, wrap, &rule, cancel)?;
        }
        if cancel() {
            return None;
        }
        let tiles = Buckets::build(scale, groups.iter().map(|c| c.xy));
        Some(ClusterTiles { groups, tiles })
    }
}

fn merge(
    input: Arc<Vec<Cluster>>,
    scale: f64,
    expansion: f64,
    wrap: bool,
    rule: &Overlap,
    cancel: &dyn Fn() -> bool,
) -> Option<Arc<Vec<Cluster>>> {
    if input.len() < 2 {
        return Some(input);
    }
    let diameter = input.iter().map(|c| c.radius).fold(0., f64::max) * 2.;
    let cols = (scale / (2. * diameter)).floor().clamp(1., 1e15) as i64;
    let cells = if wrap { cols as f64 } else { scale / (2. * diameter) };
    // Each cell spans at least two search diameters, so just the four
    // cells around the nearest corner can contribute. Fold distant cells
    // into the same table and verify distance before accepting a candidate.
    let len = (input.len() * 2).next_power_of_two();
    let mut heads = vec![u32::MAX; len];
    let slot = |x: i64, y: i64| {
        let x = if wrap { x.rem_euclid(cols) } else { x };
        ((y as usize).wrapping_mul(0x9e3779b1) ^ (x as usize).wrapping_mul(0x85ebca77)) & (len - 1)
    };
    let mut next = Vec::with_capacity(input.len());
    for (i, c) in input.iter().enumerate() {
        if i % 16384 == 0 && cancel() {
            return None;
        }
        let [x, y] = c.xy.map(|v| (v * cells).floor() as i64);
        next.push(std::mem::replace(&mut heads[slot(x, y)], i as u32));
    }
    let mut taken = vec![false; input.len()];
    let mut out = Vec::new();
    for (i, &seed) in input.iter().enumerate() {
        if i % 16384 == 0 && cancel() {
            return None;
        }
        if taken[i] {
            continue;
        }
        taken[i] = true;
        let [x, y] = seed.xy.map(|v| ((v * cells).round() as i64).max(i64::MIN + 1));
        let mut count = seed.count;
        let mut sum = [0., 0.];
        // Test against the original seed, never a moving centroid.
        for row in [y - 1, y] {
            for column in [x - 1, x] {
                let mut j = heads[slot(column, row)];
                while j != u32::MAX && j > i as u32 {
                    let idx = j as usize;
                    j = next[idx];
                    if taken[idx] {
                        continue;
                    }
                    let other = input[idx];
                    let mut dx = other.xy[0] - seed.xy[0];
                    if wrap {
                        dx -= dx.round();
                    }
                    let dy = other.xy[1] - seed.xy[1];
                    if rule.enough(seed.radius, other.radius, (dx * dx + dy * dy) * scale * scale) {
                        taken[idx] = true;
                        count += other.count;
                        sum[0] += dx * f64::from(other.count);
                        sum[1] += dy * f64::from(other.count);
                    }
                }
            }
        }
        if count == seed.count {
            out.push(seed);
        } else {
            let mut xy = [seed.xy[0] + sum[0] / f64::from(count), seed.xy[1] + sum[1] / f64::from(count)];
            if wrap {
                xy[0] = xy[0].rem_euclid(1.);
            }
            out.push(Cluster { xy, count, expansion_scale: expansion, ..seed });
        }
    }
    if out.len() == input.len() {
        return Some(input);
    }
    out.shrink_to_fit();
    Some(Arc::new(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(x: &[f64]) -> PointSet {
        PointSet { xy: x.iter().map(|&v| [v, 0.5]).collect(), feat: (0..x.len() as u32).collect() }
    }

    #[test]
    fn overlap_matches_dot_area_and_can_require_coincident_centres() {
        let rule = Overlap::new(20.);
        assert!(rule.enough(5., 5., 6.86_f64.powi(2)));
        assert!(!rule.enough(5., 5., 6.88_f64.powi(2)));
        assert!(rule.enough(5., 10., 10. * 10.));
        assert!(!rule.enough(10., 5., 14. * 14.));
        assert!(Overlap::new(100.).enough(5., 5., 0.));
        assert!(!Overlap::new(100.).enough(5., 5., 0.001));
    }

    #[test]
    fn weighted_groups_cross_tile_edges_and_expand_to_whole_children() {
        let mut pyramid = Pyramid::default();
        let pts = points(&[0.499, 0.501, 0.506]);
        let mut query = |s| pyramid.query(&pts, &[5.; 3], s, true, 20., &|| false).unwrap();
        let coarse = query(1024.);
        assert_eq!(coarse.groups.len(), 1);
        let group = &coarse.groups[0];
        assert_eq!(group.count, 3);
        assert!((group.xy[0] - 0.502).abs() < 1e-12);
        let fine = query(group.expansion_scale);
        assert_eq!(fine.groups.iter().map(|c| c.count).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(query(fine.groups[0].expansion_scale).groups.len(), 3);
        assert_eq!(query(1024.).groups, coarse.groups);
        let t = crate::camera::Transform::linear([0.5, 0.5], [100., 100.], [1024.; 2]);
        assert_eq!(coarse.tiles.visible(&coarse.groups, t, [200.; 2], 24., false).count(), 1);
    }

    #[test]
    fn never_group_separate_dots_just_because_zoom_is_fractional() {
        let mut pyramid = Pyramid::default();
        let pts = points(&[0.25, 0.256]);
        let mut query = |s| pyramid.query(&pts, &[5.; 2], s, true, 20., &|| false).unwrap();
        assert_eq!(query(1024.).groups.len(), 1);
        assert_eq!(query(1290.).groups.len(), 2);
        assert_eq!(query(1120.).groups.len(), 1);
    }

    #[test]
    fn longitude_wraps_only_on_geographic_maps() {
        let pts = points(&[0.999, 0.001]);
        let query = |wrap| Pyramid::default().query(&pts, &[5.; 2], 1024., wrap, 20., &|| false).unwrap();
        let globe = query(true);
        assert_eq!(globe.groups.len(), 1);
        assert!(globe.groups[0].xy[0].min(1. - globe.groups[0].xy[0]) < 1e-12);
        assert_eq!(query(false).groups.len(), 2);
    }

    #[test]
    fn large_and_small_field_sized_dots_use_their_actual_radii() {
        let set = points(&[0.1, 0.109, 0.8, 0.809]);
        let tiles = Pyramid::default().query(&set, &[10., 5., 3., 4.], 1024., true, 20., &|| false).unwrap();
        assert_eq!(tiles.groups.iter().map(|c| c.count).collect::<Vec<_>>(), [2, 1, 1]);
    }

    #[test]
    fn deepest_tiles_retain_even_identical_source_rows() {
        let pts = points(&[0.5; 3]);
        let mut pyramid = Pyramid::default();
        let low = pyramid.query(&pts, &[5.; 3], 1024., true, 20., &|| false).unwrap();
        let high =
            pyramid.query(&pts, &[5.; 3], low.groups[0].expansion_scale, true, 20., &|| false).unwrap();
        assert_eq!(high.groups.len(), 3);
    }
}
