//! Aggregation layers: heatmap (kernel density), hexagon and grid bins, and clusters.
//!
//! All pure functions over a [`PointSet`] (one representative point per feature: the point
//! itself, or the centre of a line's or polygon's box) so they can run on a worker thread
//! and be tested without a window. The worker caches heat indices across all zoom
//! levels and cluster results at half-octave intervals.

use crate::camera::Transform;
use crate::classify;
use crate::model::MapFeature;
use crate::projection::Surface;
use crate::style::{BinOptions, BinValue, HeatmapOptions, LayerStyle};
use crate::world::{Part, Prepared, for_each_part};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use theta_geo::{BBox, Coord};

/// Representative points of one layer's features.
#[derive(Clone, Debug, Default)]
pub struct PointSet {
    /// World coordinates.
    pub xy: Vec<Coord>,
    /// Index into `Prepared::features`.
    pub feat: Vec<u32>,
}

/// Build the point set of `layer`: every point vertex, or the box centre of lines and polygons.
pub fn point_set(prep: &Prepared, layer: usize) -> PointSet {
    let mut s = PointSet::default();
    for (i, f) in prep.features.iter().enumerate() {
        if f.layer != layer {
            continue;
        }
        if f.kinds.points && !f.kinds.lines && !f.kinds.polygons {
            for_each_part(&f.geom, &mut |p| {
                if let Part::Point(c) = p {
                    s.xy.push(c);
                    s.feat.push(i as u32);
                }
            });
        } else {
            s.xy.push(f.bbox.center());
            s.feat.push(i as u32);
        }
    }
    s
}

/// Numeric weights of `col` for each point (`NaN` for NULL and non-numbers).
pub fn weights(src: &[MapFeature], prep: &Prepared, set: &PointSet, col: usize) -> Vec<f32> {
    set.feat
        .iter()
        .map(|f| {
            let s = &src[prep.features[*f as usize].src];
            s.values.get(col).and_then(|v| v.num()).map_or(f32::NAN, |x| x as f32)
        })
        .collect()
}

/// What the view looks like when an aggregation is computed.
#[derive(Clone, Debug)]
pub struct AggView {
    /// World to screen.
    pub transform: Transform,
    /// Viewport size in px.
    pub size: [f64; 2],
    /// World copies to draw: offset `k` and the data-space rectangle visible in that copy
    /// (`Core::copy_queries`). Data is never drawn outside its copy's rectangle, so a zoomed-out
    /// world shows each feature once.
    pub copies: Vec<(f64, BBox)>,
}

impl AggView {
    /// Group the whole layer once per half zoom. Neither the globe's apparent
    /// radius nor the current latitude is a measure of Mercator zoom.
    pub fn lattice(camera: crate::camera::Camera) -> Self {
        let level = cluster_level(camera.transform().scale[0]);
        let scale = 2f64.powf(f64::from(level) / 2.);
        Self {
            transform: Transform::linear(
                [0.; 2],
                [0.; 2],
                [scale, scale.copysign(camera.transform().scale[1])],
            ),
            size: [0.; 2],
            copies: Vec::new(),
        }
    }
}

// ---- heatmap -------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Sample {
    xy: Coord,
    weight: f32,
}

/// A camera-independent tree shared by the live view and the precision pass.
/// Each branch stores a weighted centre, so collapsing a dense neighbourhood
/// preserves its mass and first moment as the camera moves.
pub struct HeatIndex {
    points: Vec<Sample>,
    nodes: Vec<HeatNode>,
    // Only the live pass uses this cache. The worker never blocks drawing.
    preview: Mutex<Option<(f64, MercatorField)>>,
}

struct HeatNode {
    bounds: BBox,
    centre: Sample,
    points: std::ops::Range<usize>,
    children: Option<[usize; 2]>,
}

impl HeatIndex {
    pub fn new(set: &PointSet, weights: Option<&[f32]>) -> Self {
        let points = set
            .xy
            .iter()
            .enumerate()
            .filter_map(|(i, &xy)| {
                let weight = weights.map_or(1., |w| w[i]);
                (weight.is_finite() && weight > 0.).then_some(Sample { xy, weight })
            })
            .collect();
        let mut index = Self { points, nodes: Vec::new(), preview: Mutex::default() };
        if !index.points.is_empty() {
            index.build(0, index.points.len());
        }
        index
    }

    fn build(&mut self, start: usize, end: usize) -> usize {
        let points = &mut self.points[start..end];
        let first = points[0].xy;
        let mut bounds = BBox { min: first, max: first };
        let mut sum = [0.; 2];
        let mut mass = 0.;
        for &Sample { xy, weight } in points.iter() {
            bounds = bounds.union(BBox { min: xy, max: xy });
            mass += f64::from(weight);
            for axis in 0..2 {
                sum[axis] += (xy[axis] - first[axis]) * f64::from(weight);
            }
        }
        let xy = [first[0] + sum[0] / mass, first[1] + sum[1] / mass];
        let centre = Sample { xy, weight: mass as f32 };
        let children = if points.len() > 16 && bounds.min != bounds.max {
            let axis = usize::from(bounds.width() < bounds.height());
            let mid = points.len() / 2;
            points.select_nth_unstable_by(mid, |a, b| a.xy[axis].total_cmp(&b.xy[axis]));
            Some([self.build(start, start + mid), self.build(start + mid, end)])
        } else {
            None
        };
        self.nodes.push(HeatNode { bounds, centre, points: start..end, children });
        self.nodes.len() - 1
    }

    /// A fixed transfer curve in units of one average observation. A single
    /// point stays cool and a hot neighbourhood elsewhere cannot recolour it.
    fn unit(&self) -> f32 {
        self.nodes.last().map_or(1., |root| root.centre.weight / self.points.len() as f32)
    }

    fn visit(
        &self,
        visible: impl Fn(BBox) -> bool,
        tolerance: f64,
        budget: usize,
        cancel: &dyn Fn() -> bool,
        mut emit: impl FnMut(Sample),
    ) -> Option<()> {
        let Some(root) = self.nodes.len().checked_sub(1) else { return Some(()) };
        if !visible(self.nodes[root].bounds) {
            return Some(());
        }
        let mut stack = vec![(root, budget)];
        let mut count = 0usize;
        while let Some((i, budget)) = stack.pop() {
            count += 1;
            if count.is_multiple_of(2048) && cancel() {
                return None;
            }
            let n = &self.nodes[i];
            if budget <= 1 || n.bounds.width().max(n.bounds.height()) <= tolerance {
                emit(n.centre);
            } else if let Some([a, b]) = n.children {
                // Spend the whole budget on the visible side when zoomed in.
                let left = visible(self.nodes[a].bounds);
                let right = visible(self.nodes[b].bounds);
                let share = if left && right { budget / 2 } else { budget };
                if left {
                    stack.push((a, share));
                }
                if right {
                    stack.push((b, share));
                }
            } else if n.points.len() <= budget {
                for p in &self.points[n.points.clone()] {
                    emit(*p);
                }
            } else {
                emit(n.centre);
            }
        }
        Some(())
    }
}

fn cell_index(v: f64, cell: f64) -> i32 {
    (v / cell).floor().clamp(-1.0e9, 1.0e9) as i32
}

/// Keep the scalar field separate from the colour ramp. Sampling pre-coloured
/// cells mixes transparent black into the edges and loses intermediate colours.
#[derive(Clone, Debug)]
pub struct HeatRaster {
    pub w: usize,
    pub h: usize,
    density: Vec<f32>,
    ramp: Vec<[u8; 4]>,
    step: f64,
    #[cfg(test)]
    pub max_density: f32,
}

impl HeatRaster {
    fn sample(&self, [x, y]: Coord) -> [u8; 4] {
        let (u, v) = (x / self.step, y / self.step);
        if !(0.0..self.w as f64).contains(&u) || !(0.0..self.h as f64).contains(&v) {
            return [0; 4];
        }
        let (u, v) = ((u - 0.5).max(0.), (v - 0.5).max(0.));
        let (x0, y0) = (u as usize, v as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (dx, dy) = (u.fract() as f32, v.fract() as f32);
        let row = |y: usize| self.density[y * self.w + x0] * (1. - dx) + self.density[y * self.w + x1] * dx;
        let d = row(y0) * (1. - dy) + row(y1) * dy;
        self.ramp[(d.round() as usize).min(self.ramp.len() - 1)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeatTarget {
    pub transform: Transform,
    pub surface: Option<Surface>,
    pub size: Coord,
    pub scale_factor: f64,
}

pub struct HeatPixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl HeatTarget {
    pub fn render(
        self,
        index: &HeatIndex,
        view: &AggView,
        style: &LayerStyle,
        live: bool,
        cancel: &dyn Fn() -> bool,
    ) -> Option<HeatPixels> {
        let field = screen_density(index, view, self, &style.heatmap, style.opacity, live, cancel)?;
        self.project(&field, if live { 196_608. } else { 16_777_216. }, cancel)
    }

    fn project(self, field: &HeatRaster, max_samples: f64, cancel: &dyn Fn() -> bool) -> Option<HeatPixels> {
        let [w, h] = self.size;
        let scale = self.scale_factor.min((max_samples / (w * h)).sqrt());
        let width = (w * scale).round().max(1.) as u32;
        let height = (h * scale).round().max(1.) as u32;
        let mut bgra = vec![0; width as usize * height as usize * 4];
        let dx = w / f64::from(width);
        let dy = h / f64::from(height);
        let mask = self.surface.map(|s| s.camera.globe_mask(2. * dx.max(dy)));
        for (y, row) in bgra.chunks_exact_mut(width as usize * 4).enumerate() {
            if y % 16 == 0 && cancel() {
                return None;
            }
            let py = (y as f64 + 0.5) * dy;
            for (i, chunk) in row.as_chunks_mut::<4>().0.chunks_mut(64).enumerate() {
                let p = |j: usize| [((i * 64 + j) as f64 + 0.5) * dx, py];
                for (j, pixel) in chunk.iter_mut().enumerate() {
                    *pixel = field.sample(p(j));
                }
                // Interior spans need no per-pixel clipping.
                if let Some(coverage) = &mask
                    && chunk.iter().any(|p| p[3] > 0)
                    && (coverage(p(0)) < 1. || coverage(p(chunk.len() - 1)) < 1.)
                {
                    for (j, pixel) in chunk.iter_mut().enumerate() {
                        if pixel[3] > 0 {
                            pixel[3] = (f64::from(pixel[3]) * coverage(p(j))).round() as u8;
                        }
                    }
                }
            }
        }
        Some(HeatPixels { width, height, bgra })
    }
}

fn gaussian_kernel(sigma: f64) -> Vec<f32> {
    let half = (sigma * 3.0).ceil().max(1.0) as isize;
    let mut k: Vec<f32> =
        (-half..=half).map(|i| (-((i * i) as f64) / (2.0 * sigma * sigma)).exp() as f32).collect();
    let sum: f32 = k.iter().sum();
    k.iter_mut().for_each(|x| *x /= sum);
    k
}

fn blur(src: &[f32], w: usize, h: usize, kernel: &[f32], cancel: &dyn Fn() -> bool) -> Option<Vec<f32>> {
    let half = (kernel.len() / 2) as isize;
    let mut tmp = vec![0f32; w * h];
    for y in 0..h {
        if y % 32 == 0 && cancel() {
            return None;
        }
        let row = &src[y * w..(y + 1) * w];
        // Skip empty rows quickly: most of a sparse map is empty.
        if row.iter().all(|v| *v == 0.0) {
            continue;
        }
        let dst = &mut tmp[y * w..(y + 1) * w];
        for (x, &weight) in row.iter().enumerate().filter(|(_, v)| **v != 0.) {
            let start = x.saturating_sub(half as usize);
            let end = (x + half as usize + 1).min(w);
            let offset = start + half as usize - x;
            for (d, k) in dst[start..end].iter_mut().zip(&kernel[offset..]) {
                *d += weight * k;
            }
        }
    }
    // Accumulate whole rows so the vertical pass reads contiguous memory.
    let mut out = vec![0f32; w * h];
    for (y, row) in tmp.chunks_exact(w).enumerate() {
        if y % 16 == 0 && cancel() {
            return None;
        }
        if row.iter().all(|v| *v == 0.) {
            continue;
        }
        for (i, &k) in kernel.iter().enumerate() {
            let dy = (y + i) as isize - half;
            if (0..h as isize).contains(&dy) {
                let start = dy as usize * w;
                for (d, v) in out[start..start + w].iter_mut().zip(row) {
                    *d += v * k;
                }
            }
        }
    }
    Some(out)
}

/// GPUI applies the image alpha during compositing. Premultiplying here too
/// darkens translucent colours and leaves a grey ring around each hotspot.
pub fn heat_color(t: f32, o: &HeatmapOptions, opacity: f32) -> [u8; 4] {
    let t = ((t - o.threshold) / (1. - o.threshold)).clamp(0., 1.);
    if t <= 0. || opacity <= 0. {
        return [0; 4];
    }
    let x = (t / 0.32).min(1.);
    let alpha = x * x * (3. - 2. * x) * (0.86 + 0.10 * t) * opacity;
    let [r, g, b] = o.palette.sample(t, o.reversed);
    [b, g, r, (alpha * 255.).round() as u8]
}

#[cfg(test)]
pub fn kde(
    index: &HeatIndex,
    view: &AggView,
    o: &HeatmapOptions,
    opacity: f32,
    cancel: &dyn Fn() -> bool,
) -> Option<HeatRaster> {
    let target = HeatTarget { transform: view.transform, size: view.size, surface: None, scale_factor: 1. };
    screen_density(index, view, target, o, opacity, false, cancel)
}

/// Only the display sampling rate changes between preview and final render.
fn screen_density(
    index: &HeatIndex,
    view: &AggView,
    source: HeatTarget,
    o: &HeatmapOptions,
    opacity: f32,
    live: bool,
    cancel: &dyn Fn() -> bool,
) -> Option<HeatRaster> {
    let step = if live {
        // Bound the preview cost in screen space. Only sampling density
        // changes with quality, never the positions or kernel radius.
        (view.size[0] * view.size[1] / 80_000.).sqrt().max(2.)
    } else {
        (f64::from(o.radius_px) / 8.).clamp(1., 2.)
    };
    let (rw, rh) =
        ((view.size[0] / step).ceil().max(1.0) as usize, (view.size[1] / step).ceil().max(1.0) as usize);
    let sigma_screen = f64::from(o.radius_px) / 2.0;
    const LAST: usize = 4095;
    let ramp = (0..=LAST).map(|i| heat_color(i as f32 / LAST as f32, o, opacity)).collect();
    let unit = index.unit();
    // Give dense layers more range at overview zooms. As the kernel
    // narrows, smoothly restore sensitivity to individual observations.
    let scale = source.surface.map_or(source.transform.scale[0], |s| s.camera.world());
    let sigma = sigma_screen / scale;
    let overview = if source.transform.scale[1] > 0. { (sigma * 128.).min(1.) as f32 } else { 0. };
    let reference = unit * (2.5_f32.max(0.5 * (index.points.len() as f32).sqrt() * overview));
    let transfer = |d: f32| LAST as f32 * o.intensity * d / (reference + d);
    if source.transform.scale[1] > 0. {
        // Sample the same geographic kernel all the way to the horizon.
        // Projecting point centres before convolution squeezes unrelated
        // observations together at the rim and drops those just behind it.
        let globe = source.surface.map(|s| s.camera.globe_sampler());
        let mut field = if live {
            index
                .preview
                .lock()
                .ok()
                .and_then(|mut cache| cache.take())
                .filter(|(s, _)| *s == sigma)
                .map(|(_, field)| field)
                .unwrap_or_default()
        } else {
            MercatorField::default()
        };
        let mut density = vec![0.; rw * rh];
        for (y, row) in density.chunks_exact_mut(rw).enumerate() {
            if y % 8 == 0 && cancel() {
                return None;
            }
            for (x, d) in row.iter_mut().enumerate() {
                let p = [(x as f64 + 0.5) * step, (y as f64 + 0.5) * step];
                let w = if let Some(project) = &globe {
                    let Some(w) = project(p) else {
                        continue;
                    };
                    w
                } else {
                    let [u, v] = source.transform.invert(p);
                    if (u - source.transform.center[0]).abs() > 0.5 {
                        continue;
                    }
                    [u.rem_euclid(1.), v]
                };
                *d = transfer(field.sample(index, w, sigma, cancel)?);
            }
        }
        if live && let Ok(mut cache) = index.preview.lock() {
            *cache = Some((sigma, field));
        }
        return Some(HeatRaster {
            w: rw,
            h: rh,
            step,
            ramp,
            #[cfg(test)]
            max_density: density.iter().copied().fold(0., f32::max),
            density,
        });
    }
    // On an axis-aligned plane the two 1-D convolutions are equivalent
    // and avoid a tree traversal per sample on large data sets.
    let mut transform = view.transform;
    transform.half = transform.half.map(|v| v / step);
    transform.scale = transform.scale.map(|v| v / step);
    let mut density =
        convolve(index, transform, &view.copies, [rw, rh], (sigma_screen / step).max(0.5), cancel)?;
    if density.is_empty() {
        density.resize(rw * rh, 0.);
    }
    #[cfg(test)]
    let max = density.iter().copied().fold(0., f32::max);
    for d in &mut density {
        *d = transfer(*d);
    }
    Some(HeatRaster {
        w: rw,
        h: rh,
        density,
        ramp,
        step,
        #[cfg(test)]
        max_density: max,
    })
}

/// Gaussian convolution on a flat lattice, with a halo so adjacent patches
/// compute identical samples at their common boundary.
fn convolve(
    index: &HeatIndex,
    transform: Transform,
    copies: &[(f64, BBox)],
    [rw, rh]: [usize; 2],
    sigma: f64,
    cancel: &dyn Fn() -> bool,
) -> Option<Vec<f32>> {
    // Include the kernel outside the viewport so panning past a point
    // gradually reveals its influence before the point itself enters.
    let kernel = gaussian_kernel(sigma);
    let pad = kernel.len() / 2;
    let (w, h) = (rw + 2 * pad, rh + 2 * pad);
    let margin = (pad + 1) as f64;
    let mut acc = Vec::new();
    let scale = transform.scale[0].abs().max(1e-300);
    let mw = margin / scale;
    let tolerance = 0.5 / scale;
    for &(k, mut area) in copies {
        if cancel() {
            return None;
        }
        area.min = area.min.map(|v| v - mw);
        area.max = area.max.map(|v| v + mw);
        index.visit(
            |b| area.intersects(&b),
            tolerance,
            usize::MAX,
            cancel,
            |p| {
                let s = transform.apply([p.xy[0] + k, p.xy[1]]);
                if s[0] < -margin || s[1] < -margin || s[0] > rw as f64 + margin || s[1] > rh as f64 + margin
                {
                    return;
                }
                if acc.is_empty() {
                    acc.resize(w * h, 0f32);
                }
                let (fx, fy) = (s[0] + pad as f64 - 0.5, s[1] + pad as f64 - 0.5);
                let (ix, iy) = (fx.floor(), fy.floor());
                let (ax, ay) = ((fx - ix) as f32, (fy - iy) as f32);
                for (dx, dy, wt) in [
                    (0, 0, (1.0 - ax) * (1.0 - ay)),
                    (1, 0, ax * (1.0 - ay)),
                    (0, 1, (1.0 - ax) * ay),
                    (1, 1, ax * ay),
                ] {
                    let (px, py) = (ix as isize + dx, iy as isize + dy);
                    if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                        acc[py as usize * w + px as usize] += p.weight * wt;
                    }
                }
            },
        )?;
    }
    if acc.is_empty() {
        return Some(Vec::new());
    }
    let dens = blur(&acc, w, h, &kernel, cancel)?;
    let rows = dens.chunks_exact(w).skip(pad).take(rh).map(|r| &r[pad..pad + rw]);

    let unit_peak = kernel[pad].powi(2);
    Some(rows.flatten().map(|d| d / unit_peak).collect())
}

/// Only materialise patches sampled by this frame. A neighbourhood's
/// position, extent and kernel are independent of the screen and bearing.
#[derive(Default)]
struct MercatorField {
    patches: HashMap<(i32, i32), Vec<f32>>,
}

impl MercatorField {
    fn sample(
        &mut self,
        index: &HeatIndex,
        [x, y]: Coord,
        sigma: f64,
        cancel: &dyn Fn() -> bool,
    ) -> Option<f32> {
        const SIDE: usize = 32;
        const STRIDE: usize = SIDE + 1;
        let scale = (4. / sigma).round().max(1.);
        let [u, v] = [x * scale, y * scale];
        let key = (cell_index(u, SIDE as f64), cell_index(v, SIDE as f64));
        let origin = [key.0, key.1].map(|i| f64::from(i) * SIDE as f64);
        if self.patches.len() >= 2048 {
            self.patches.clear();
        }
        let patch = match self.patches.entry(key) {
            std::collections::hash_map::Entry::Occupied(p) => p.into_mut(),
            std::collections::hash_map::Entry::Vacant(p) => {
                let t = Transform::linear(origin.map(|s| s / scale), [0.5; 2], [scale; 2]);
                let area = t.world_rect([STRIDE as f64; 2], 0.);
                let copies = [-1., 0., 1.].map(|k| {
                    (k, BBox { min: [area.min[0] - k, area.min[1]], max: [area.max[0] - k, area.max[1]] })
                });
                p.insert(convolve(index, t, &copies, [STRIDE; 2], sigma * scale, cancel)?)
            }
        };
        if patch.is_empty() {
            return Some(0.);
        }
        let local = |offset: f64| (offset as usize).min(SIDE - 1);
        let i = local(v - origin[1]) * STRIDE + local(u - origin[0]);
        let (dx, dy) = ((u - u.floor()) as f32, (v - v.floor()) as f32);
        let row = |i: usize| patch[i] * (1. - dx) + patch[i + 1] * dx;
        Some(row(i) * (1. - dy) + row(i + STRIDE) * dy)
    }
}

// ---- hexagon and grid bins -----------------------------------------------------------

/// One hexagon or square.
#[derive(Clone, Debug, PartialEq)]
pub struct BinCell {
    /// Lattice column (axial `q` for hexagons).
    pub cx: i32,
    /// Lattice row (axial `r` for hexagons).
    pub cy: i32,
    /// Centre in world coordinates.
    pub center: Coord,
    /// Features in the cell.
    pub count: u32,
    /// Sum of the column over features that have a number.
    pub sum: f64,
    /// Smallest such number.
    pub min: f64,
    /// Largest such number.
    pub max: f64,
    /// How many features had a number.
    pub numeric: u32,
    /// The cell's displayed value.
    pub value: f64,
    /// Colour class of `value`.
    pub class: u8,
}

/// Binned cells plus what is needed to draw, colour and look them up.
#[derive(Clone, Debug)]
pub struct BinResult {
    /// Hexagons (else squares).
    pub hex: bool,
    /// Cell width in world units (hexagon across flats, square side).
    pub cell_world: f64,
    /// The scale (px per world unit) the lattice was built at.
    pub scale: f64,
    /// Occupied cells.
    pub cells: Vec<BinCell>,
    /// `(cx, cy)` to index in `cells`.
    pub lookup: HashMap<(i32, i32), usize>,
    /// Class edges of the values (see `classify::breaks`).
    pub edges: Vec<f64>,
    /// Colour per class.
    pub colors: Vec<[u8; 3]>,
    /// What `value` is.
    pub what: BinValue,
}

const SQRT3: f64 = 1.732_050_807_568_877_2;

fn hex_round(q: f64, r: f64) -> (i32, i32) {
    let (x, z) = (q, r);
    let y = -x - z;
    let (mut rx, mut ry, mut rz) = (x.round(), y.round(), z.round());
    let (dx, dy, dz) = ((rx - x).abs(), (ry - y).abs(), (rz - z).abs());
    if dx > dy && dx > dz {
        rx = -ry - rz;
    } else if dy > dz {
        ry = -rx - rz;
    } else {
        rz = -rx - ry;
    }
    let _ = ry;
    (rx as i32, rz as i32)
}

/// The cell of `p` (world) for a lattice of `cell_world`-wide cells at `scale`.
pub fn cell_at(hex: bool, cell_world: f64, scale: f64, p: Coord) -> (i32, i32) {
    if hex {
        let r = cell_world * scale / SQRT3;
        let (u, v) = (p[0] * scale, p[1] * scale);
        hex_round((SQRT3 / 3.0 * u - v / 3.0) / r, (2.0 / 3.0 * v) / r)
    } else {
        (cell_index(p[0], cell_world), cell_index(p[1], cell_world))
    }
}

/// Centre of a lattice cell in world coordinates.
pub fn cell_center(hex: bool, cell_world: f64, scale: f64, c: (i32, i32)) -> Coord {
    if hex {
        let r = cell_world * scale / SQRT3;
        let (q, rr) = (f64::from(c.0), f64::from(c.1));
        [r * SQRT3 * (q + rr / 2.0) / scale, r * 1.5 * rr / scale]
    } else {
        [(f64::from(c.0) + 0.5) * cell_world, (f64::from(c.1) + 0.5) * cell_world]
    }
}

/// The six corners of a hexagon of width `cell_world` around `center` (pointy top).
pub fn hex_corners(cell_world: f64, center: Coord) -> [Coord; 6] {
    let r = cell_world / SQRT3;
    std::array::from_fn(|k| {
        let a = std::f64::consts::PI / 3.0 * k as f64 - std::f64::consts::PI / 6.0;
        [center[0] + r * a.cos(), center[1] + r * a.sin()]
    })
}

/// Bin all points into hexagons or squares of `o.cell_px` px at the view's scale.
/// The lattice is anchored at the world origin, so panning never reshuffles membership.
/// `w` holds the numeric column for Sum/Mean/Min/Max.
pub fn bin(
    pts: &PointSet,
    w: Option<&[f32]>,
    view: &AggView,
    hex: bool,
    o: &BinOptions,
    cancel: &dyn Fn() -> bool,
) -> Option<BinResult> {
    let scale = view.transform.scale[0].abs();
    // Fit a whole number of columns around the equator so seam cells meet.
    let columns =
        if view.transform.scale[1] > 0. { (scale / f64::from(o.cell_px)).round().max(1.) as i32 } else { 0 };
    let cell_world = if columns > 0 { 1. / f64::from(columns) } else { f64::from(o.cell_px) / scale };
    let mut map: HashMap<(i32, i32), BinCell> = HashMap::new();
    for (i, c) in pts.xy.iter().enumerate() {
        if i % 65536 == 0 && cancel() {
            return None;
        }
        let mut key = cell_at(hex, cell_world, scale, *c);
        if columns > 0 {
            key.0 = key.0.rem_euclid(columns);
        }
        let cell = map.entry(key).or_insert_with(|| BinCell {
            cx: key.0,
            cy: key.1,
            center: cell_center(hex, cell_world, scale, key),
            count: 0,
            sum: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            numeric: 0,
            value: 0.0,
            class: 0,
        });
        cell.count += 1;
        if let Some(x) = w.map(|w| w[i]).filter(|x| !x.is_nan()) {
            let x = f64::from(x);
            cell.sum += x;
            cell.min = cell.min.min(x);
            cell.max = cell.max.max(x);
            cell.numeric += 1;
        }
    }
    let mut cells: Vec<BinCell> = map.into_values().collect();
    cells.sort_by_key(|c| (c.cy, c.cx));
    let what = if w.is_some() { o.value } else { BinValue::Count };
    cells.retain_mut(|c| {
        c.value = match what {
            BinValue::Count => f64::from(c.count),
            _ if c.numeric == 0 => return false,
            BinValue::Sum => c.sum,
            BinValue::Mean => c.sum / f64::from(c.numeric),
            BinValue::Min => c.min,
            BinValue::Max => c.max,
        };
        true
    });
    let values: Vec<f64> = cells.iter().map(|c| c.value).collect();
    let edges = classify::breaks(&values, o.method, o.classes);
    let n = edges.len().saturating_sub(1).max(1);
    for c in &mut cells {
        c.class = classify::class_of(&edges, c.value) as u8;
    }
    let lookup = cells.iter().enumerate().map(|(i, c)| ((c.cx, c.cy), i)).collect();
    Some(BinResult {
        hex,
        cell_world,
        scale,
        cells,
        lookup,
        edges,
        colors: o.palette.classes(n, o.reversed),
        what,
    })
}

// ---- clusters ------------------------------------------------------------------------

/// A group of nearby points (or one point).
#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    /// Mean position (world).
    pub xy: Coord,
    /// Points in it.
    pub count: u32,
    /// Box of its points.
    pub bbox: BBox,
    /// First feature in it (the feature itself when `count == 1`).
    pub feature: u32,
}

/// Half-octave zoom level used to key cluster results: radius error stays under 41%.
pub fn cluster_level(scale: f64) -> i32 {
    (scale.abs().log2() * 2.0).floor() as i32
}

/// Greedy clustering for `level`: each point joins the first cluster within `radius_px`
/// (found through a cell grid), else starts one. Deterministic in input order. `None` when
/// `cancel` fired.
pub fn cluster(
    pts: &PointSet,
    level: i32,
    radius_px: f64,
    cancel: &dyn Fn() -> bool,
) -> Option<Vec<Cluster>> {
    let scale = 2f64.powf(f64::from(level) / 2.0);
    let r = radius_px / scale;
    let r2 = r * r;
    let mut out: Vec<Cluster> = Vec::new();
    let mut grid: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
    for (i, c) in pts.xy.iter().enumerate() {
        if i % 65536 == 0 && cancel() {
            return None;
        }
        let (gx, gy) = (cell_index(c[0], r), cell_index(c[1], r));
        let mut hit: Option<u32> = None;
        'search: for dy in -1..=1 {
            for dx in -1..=1 {
                if let Some(v) = grid.get(&(gx + dx, gy + dy)) {
                    for &ci in v {
                        let cl = &out[ci as usize];
                        let (ex, ey) = (cl.xy[0] - c[0], cl.xy[1] - c[1]);
                        if ex * ex + ey * ey <= r2 {
                            hit = Some(ci);
                            break 'search;
                        }
                    }
                }
            }
        }
        match hit {
            Some(ci) => {
                let cl = &mut out[ci as usize];
                let n = f64::from(cl.count);
                cl.xy = [(cl.xy[0] * n + c[0]) / (n + 1.0), (cl.xy[1] * n + c[1]) / (n + 1.0)];
                cl.count += 1;
                cl.bbox = cl.bbox.union(BBox { min: *c, max: *c });
            }
            None => {
                grid.entry((gx, gy)).or_default().push(out.len() as u32);
                out.push(Cluster { xy: *c, count: 1, bbox: BBox { min: *c, max: *c }, feature: pts.feat[i] });
            }
        }
    }
    Some(out)
}

/// Circle radius in px for a cluster of `count` points.
pub fn cluster_radius(count: u32) -> f32 {
    if count <= 1 { 5.0 } else { (11.0 + 5.0 * (count as f32).log10()).min(26.0) }
}

// ---- worker --------------------------------------------------------------------------

/// Immutable inputs of aggregation jobs; replaced when the result changes.
pub struct AggSource {
    /// Data-set counter.
    pub generation: u64,
    /// Projected features.
    pub prepared: Arc<Prepared>,
    /// Source features (typed values).
    pub features: Arc<Vec<MapFeature>>,
    /// Value-column names of each layer.
    pub columns: Vec<Vec<String>>,
}

/// One aggregation to compute.
pub struct AggJob {
    /// Layer.
    pub layer: usize,
    /// Inputs.
    pub source: Arc<AggSource>,
    /// The layer's style.
    pub style: LayerStyle,
    /// The view.
    pub view: AggView,
    pub target: Option<HeatTarget>,
    pub version: u64,
    /// Request number used to cancel superseded work.
    pub seq: u64,
}

/// What a job produced.
pub enum AggOutput {
    /// Camera-independent input to live and full-resolution density passes.
    Heat(Arc<HeatIndex>),
    /// Hexagon or grid cells.
    Bins(BinResult),
    /// Clusters at a level.
    Clusters(Arc<Vec<Cluster>>),
}

/// A finished job.
pub struct AggDone {
    /// Layer.
    pub layer: usize,
    /// Data set.
    pub generation: u64,
    pub version: u64,
    pub projected: Option<(HeatTarget, HeatPixels)>,
    /// The result.
    pub out: AggOutput,
    /// Milliseconds spent computing (for the performance report).
    pub millis: f64,
}

struct AggShared {
    pending: Mutex<Vec<AggJob>>,
    latest: Mutex<HashMap<usize, u64>>,
    wake: Condvar,
    shutdown: AtomicU64,
    results: async_channel::Sender<AggDone>,
}

/// One background thread computing aggregations. Submitting a job for a layer replaces any
/// queued job for it and makes a running one for it cancel itself at its next check.
pub struct AggWorker {
    shared: Arc<AggShared>,
    /// Finished jobs.
    pub results: async_channel::Receiver<AggDone>,
    started: bool,
}

/// Wait this long after a request for a newer one before computing: a drag or a wheel spin
/// issues dozens of views per second and only the last is worth the work.
const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(60);

impl Default for AggWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl AggWorker {
    /// A worker whose thread starts on the first job.
    pub fn new() -> Self {
        let (tx, rx) = async_channel::unbounded();
        AggWorker {
            shared: Arc::new(AggShared {
                pending: Mutex::new(Vec::new()),
                latest: Mutex::new(HashMap::new()),
                wake: Condvar::new(),
                shutdown: AtomicU64::new(0),
                results: tx,
            }),
            results: rx,
            started: false,
        }
    }

    /// Queue `job`, replacing older work for its layer.
    pub fn submit(&mut self, job: AggJob) {
        if !self.started {
            self.started = true;
            let shared = self.shared.clone();
            let _ = std::thread::Builder::new().name("theta-agg".into()).spawn(move || worker_loop(shared));
        }
        self.shared.latest.lock().unwrap_or_else(|e| e.into_inner()).insert(job.layer, job.seq);
        let mut p = self.shared.pending.lock().unwrap_or_else(|e| e.into_inner());
        p.retain(|j| j.layer != job.layer);
        p.push(job);
        drop(p);
        self.shared.wake.notify_all();
    }

    /// Drop queued work and cancel running work for every layer (the data was replaced).
    pub fn cancel_all(&mut self) {
        self.shared.latest.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl Drop for AggWorker {
    fn drop(&mut self) {
        self.shared.shutdown.store(1, Ordering::SeqCst);
        self.shared.wake.notify_all();
    }
}

/// Data set, layer, weight column.
type HeatKey = (u64, usize, Option<usize>);
/// Data set, layer, half-octave level, radius bits.
type ClusterKey = (u64, usize, i32, u32);

#[derive(Default)]
struct Caches {
    sets: HashMap<(u64, usize), Arc<PointSet>>,
    weights: HashMap<(u64, usize, usize), Arc<Vec<f32>>>,
    heat: HashMap<HeatKey, Arc<HeatIndex>>,
    clusters: Vec<(ClusterKey, Arc<Vec<Cluster>>)>,
}

fn worker_loop(shared: Arc<AggShared>) {
    let mut caches = Caches::default();
    let mut generation = None;
    loop {
        let job = {
            let mut p = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if shared.shutdown.load(Ordering::SeqCst) != 0 {
                    return;
                }
                if !p.is_empty() {
                    break;
                }
                p = shared.wake.wait(p).unwrap_or_else(|e| e.into_inner());
            }
            drop(p);
            // Debounce, then take the newest of whatever is queued.
            std::thread::sleep(DEBOUNCE);
            let mut p = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
            if p.is_empty() {
                continue;
            }
            p.remove(0)
        };
        if generation != Some(job.source.generation) {
            caches = Caches::default();
            generation = Some(job.source.generation);
        }
        let seq = job.seq;
        let layer = job.layer;
        let cancel = || shared.latest.lock().map_or(true, |l| l.get(&layer) != Some(&seq));
        let started = std::time::Instant::now();
        let Some(out) = run_job(&job, &mut caches, &cancel) else { continue };
        let projected = if let (Some(target), AggOutput::Heat(index)) = (job.target, &out) {
            let Some(image) = target.render(index, &job.view, &job.style, false, &cancel) else { continue };
            Some((target, image))
        } else {
            None
        };
        let done = AggDone {
            version: job.version,
            projected,
            layer,
            generation: job.source.generation,
            out,
            millis: started.elapsed().as_secs_f64() * 1000.0,
        };
        if shared.results.send_blocking(done).is_err() {
            return;
        }
    }
}

fn column_index(cols: &[String], name: &Option<String>) -> Option<usize> {
    name.as_ref().and_then(|n| cols.iter().position(|c| c == n))
}

fn run_job(job: &AggJob, c: &mut Caches, cancel: &dyn Fn() -> bool) -> Option<AggOutput> {
    let src = &job.source;
    let gen_ = src.generation;
    let set = c
        .sets
        .entry((gen_, job.layer))
        .or_insert_with(|| Arc::new(point_set(&src.prepared, job.layer)))
        .clone();
    let cols = src.columns.get(job.layer).map(Vec::as_slice).unwrap_or(&[]);
    let mut weights_for = |col: Option<usize>| -> Option<Arc<Vec<f32>>> {
        let col = col?;
        Some(
            c.weights
                .entry((gen_, job.layer, col))
                .or_insert_with(|| Arc::new(weights(&src.features, &src.prepared, &set, col)))
                .clone(),
        )
    };
    let st = &job.style;
    match st.kind {
        crate::style::LayerKind::Heatmap => {
            let col = column_index(cols, &st.heatmap.weight);
            let w = weights_for(col);
            let key = (gen_, job.layer, col);
            c.heat.retain(|k, _| k.1 != job.layer || *k == key);
            let index = c
                .heat
                .entry(key)
                .or_insert_with(|| Arc::new(HeatIndex::new(&set, w.as_deref().map(Vec::as_slice))));
            (!cancel()).then(|| AggOutput::Heat(index.clone()))
        }
        crate::style::LayerKind::Hexagons | crate::style::LayerKind::Grid => {
            let col = column_index(cols, &st.bins.column).filter(|_| st.bins.value != BinValue::Count);
            let w = weights_for(col);
            bin(
                &set,
                w.as_deref().map(Vec::as_slice),
                &job.view,
                st.kind == crate::style::LayerKind::Hexagons,
                &st.bins,
                cancel,
            )
            .map(AggOutput::Bins)
        }
        crate::style::LayerKind::Clusters => {
            let level = cluster_level(job.view.transform.scale[0]);
            let key = (gen_, job.layer, level, st.clusters.radius_px.to_bits());
            let cl = match c.clusters.iter().find(|(k, _)| *k == key) {
                Some((_, v)) => v.clone(),
                None => {
                    let v = Arc::new(cluster(&set, level, f64::from(st.clusters.radius_px), cancel)?);
                    c.clusters.retain(|(k, _)| k.0 == gen_);
                    if c.clusters.len() >= 4 {
                        c.clusters.remove(0);
                    }
                    c.clusters.push((key, v.clone()));
                    v
                }
            };
            Some(AggOutput::Clusters(cl))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(pts: &[Coord]) -> PointSet {
        PointSet { xy: pts.to_vec(), feat: (0..pts.len() as u32).collect() }
    }

    fn view(scale: f64, center: Coord) -> AggView {
        AggView {
            transform: Transform::linear(center, [200.0, 100.0], [scale, -scale]),
            size: [400.0, 200.0],
            copies: vec![(0.0, BBox { min: [-1e9, -1e9], max: [1e9, 1e9] })],
        }
    }

    #[test]
    fn heat_interpolates_density_before_colour_and_uses_device_pixels() {
        let source = HeatTarget {
            transform: Transform::linear([1., 0.5], [2., 1.], [2., 2.]),
            size: [4., 2.],
            surface: None,
            scale_factor: 2.,
        };
        let ramp = vec![[0; 4], [0, 255, 0, 255], [255, 0, 0, 255]];
        let field = HeatRaster { w: 2, h: 1, density: vec![0., 2.], ramp, step: 2., max_density: 1. };
        let output = source.project(&field, 100., &never).unwrap();
        assert_eq!((output.width, output.height), (8, 4));
        // A colour halfway along the ramp cannot be obtained by
        // interpolating the two endpoint colours in BGRA space.
        assert_eq!(output.bgra[12..16], [0, 255, 0, 255]);
        assert!(source.project(&field, 100., &|| true).is_none());
    }

    #[test]
    fn globe_heat_softens_the_rim_without_dimming_the_interior() {
        let mut camera = meridian_map::Camera::new([0., 0.], 2., 0, 15);
        (camera.w, camera.h) = (128, 100);
        let surface = Surface::new(camera);
        let target = HeatTarget {
            transform: surface.transform(),
            surface: Some(surface),
            size: [128., 100.],
            scale_factor: 2.,
        };
        // Constant density isolates coverage from the heat kernel and palette.
        let field = HeatRaster {
            w: 1,
            h: 1,
            density: vec![0.],
            ramp: vec![[24, 66, 180, 220]],
            step: 128.,
            max_density: 1.,
        };
        for budget in [3_200., 51_200.] {
            let image = target.project(&field, budget, &never).unwrap();
            let width = image.width as usize;
            let y = image.height as usize / 2;
            let row = &image.bgra.as_chunks::<4>().0[y * width..(y + 1) * width];
            assert_eq!(row[width / 2], [24, 66, 180, 220]);
            for half in row.chunks_exact(width / 2) {
                assert!(half.iter().any(|p| p[3] == 0));
                assert!(half.iter().any(|p| p[..3] == [24, 66, 180] && (1..220).contains(&p[3])));
            }
        }
    }

    #[test]
    fn globe_heat_centres_on_a_date_line_view_and_leaves_sky_clear() {
        let mut camera = meridian_map::Camera::new([179., 0.], 2., 0, 15);
        camera.w = 34;
        camera.h = 34;
        let surface = Surface::new(camera);
        let source = HeatTarget {
            transform: surface.transform(),
            surface: Some(surface),
            size: [34., 34.],
            scale_factor: 1.,
        };
        let view = AggView {
            transform: source.transform,
            size: source.size,
            copies: vec![(0., BBox { min: [0.; 2], max: [1.; 2] })],
        };
        let grid = HeatIndex::new(&set(&[[0.002, 0.5]]), None);
        let field =
            screen_density(&grid, &view, source, &LayerStyle::default().heatmap, 1., false, &never).unwrap();
        let pixels = source.project(&field, 2_000., &never).unwrap();
        let at = |x: usize, y: usize| pixels.bgra[(y * 34 + x) * 4 + 3];
        assert_eq!(at(0, 0), 0);
        assert!(at(17, 17) > 0 && at(18, 17) > 0);
    }

    #[test]
    fn live_globe_patch_keeps_points_across_the_date_line() {
        let mut camera = meridian_map::Camera::new([179.9, 0.], 5.8, 0, 15);
        camera.w = 300;
        camera.h = 200;
        let surface = Surface::new(camera);
        let target = HeatTarget {
            transform: surface.transform(),
            surface: Some(surface),
            size: [300., 200.],
            scale_factor: 1.,
        };
        let view = AggView {
            transform: target.transform,
            size: target.size,
            copies: vec![(0., BBox { min: [0.; 2], max: [1.; 2] })],
        };
        let index = HeatIndex::new(&set(&[[0.0001, 0.5]]), None);
        let live = target.render(&index, &view, &LayerStyle::default(), true, &never).unwrap();
        assert!(live.bgra.chunks_exact(4).any(|p| p[3] > 190));
    }

    #[test]
    fn pitched_heatmap_keeps_a_round_kernel_in_world_coordinates() {
        let mut camera = meridian_map::Camera::new([151., -33.], 12., 0, 15);
        camera.w = 256;
        camera.h = 256;
        camera.rotate(65., -100.);
        let transform = crate::camera::Camera::Geo(camera).transform();
        let size = [256.; 2];
        let source = HeatTarget { transform, surface: None, size, scale_factor: 1. };
        let view = AggView { transform, size, copies: vec![(0., transform.world_rect(size, 0.))] };
        let grid = HeatIndex::new(&set(&[transform.center]), None);
        let field =
            screen_density(&grid, &view, source, &LayerStyle::default().heatmap, 1., false, &never).unwrap();
        let [x, y] = transform.center;
        let r = 20. / camera.world();
        let a = field.sample(transform.apply([x + r, y]))[3];
        let b = field.sample(transform.apply([x, y + r]))[3];
        assert!(a > 0 && a.abs_diff(b) < 15, "{a} vs {b}");
    }

    fn never() -> bool {
        false
    }

    #[test]
    fn live_heat_budget_preserves_weight_and_centre() {
        let pts = set(&(0..1024).map(|x| [x as f64, 1.]).collect::<Vec<_>>());
        let mut weights = vec![2.; pts.xy.len()];
        weights[0] = f32::NAN;
        weights[1] = -1.;
        let index = HeatIndex::new(&pts, Some(&weights));
        let mut samples = Vec::new();
        let bounds = BBox { min: [0.; 2], max: [1024.; 2] };
        index.visit(|b| b.intersects(&bounds), 0., 16, &never, |s| samples.push(s)).unwrap();
        assert!(samples.len() <= 16);
        let mass = samples.iter().map(|s| s.weight).sum::<f32>();
        assert_eq!(mass, 2044.);
        let moment = samples.iter().map(|s| s.xy[0] * f64::from(s.weight)).sum::<f64>();
        assert!((moment / f64::from(mass) - 512.5).abs() < 1e-6);
    }

    #[test]
    fn zoom_rebuilds_density_at_screen_radius_and_reveals_new_points() {
        let index = HeatIndex::new(&set(&[[0., 0.], [2.5, 0.]]), None);
        let style = LayerStyle::default();
        let render = |scale, live| {
            let view = view(scale, [0., 0.]);
            let target =
                HeatTarget { transform: view.transform, size: view.size, surface: None, scale_factor: 1. };
            target.render(&index, &view, &style, live, &never).unwrap()
        };
        let alpha = |p: &HeatPixels, x: usize| p.bgra[4 * (100 * p.width as usize + x) + 3];
        let initial = render(160., false);
        let moving = render(60., true);
        assert_eq!(alpha(&initial, 350), 0);
        assert!(alpha(&moving, 350) > 190);
        assert!(alpha(&moving, 223).abs_diff(alpha(&initial, 223)) <= 2);
        assert_eq!(moving.bgra, render(60., false).bgra);
    }

    #[test]
    fn pan_does_not_recolour_a_point_when_a_hotspot_leaves_the_view() {
        let mut coords = vec![[0., 0.]];
        coords.extend([[1.7, 0.]; 40]);
        let index = HeatIndex::new(&set(&coords), None);
        let sample = |x| {
            let v = view(100., [x, 0.]);
            let field = kde(&index, &v, &LayerStyle::default().heatmap, 1., &never).unwrap();
            field.sample(v.transform.apply([0., 0.]))
        };
        assert!(sample(0.)[3] > 0);
        assert_eq!(sample(0.), sample(-1.));
    }

    #[test]
    fn dense_overviews_preserve_contrast_between_neighbourhoods() {
        let mut coords = vec![[0.5, 0.5]; 3000];
        coords[..20].fill([0.4, 0.5]);
        coords[20..120].fill([0.6, 0.5]);
        let index = HeatIndex::new(&set(&coords), None);
        let camera = crate::camera::Camera::geo([0., 0.], 2., [800., 600.]);
        let transform = camera.transform();
        let target = HeatTarget { transform, surface: None, size: camera.size(), scale_factor: 1. };
        let view = AggView { transform, size: camera.size(), copies: vec![] };
        let field =
            screen_density(&index, &view, target, &LayerStyle::default().heatmap, 1., false, &never).unwrap();
        let at = |x| field.sample(transform.apply([x, 0.5]));
        assert!(at(0.4)[0] > at(0.6)[0] + 50);
        assert!(at(0.4)[3] > 180);
    }

    #[test]
    fn density_is_continuous_across_patches_and_the_antimeridian() {
        let index = HeatIndex::new(&set(&[[0., 0.5], [0.999, 0.5], [0.5, 0.5]]), None);
        let mut field = MercatorField::default();
        let mut sample = |x| field.sample(&index, [x, 0.5], 4. / 512., &never).unwrap();
        assert!(sample(0.) > 1.9);
        assert!((sample(0.) - sample(1.)).abs() < 0.001);
        assert!((sample(0.5 - 1e-8) - sample(0.5 + 1e-8)).abs() < 0.001);
    }

    #[test]
    fn rotating_globe_keeps_peak_colours_and_separation() {
        let index = HeatIndex::new(&set(&[[0.5, 0.5], [0.53, 0.5]]), None);
        let peak = |lon| {
            let mut c = meridian_map::Camera::new([lon, 0.], 2., 0, 15);
            (c.w, c.h) = (800, 800);
            let s = Surface::new(c);
            let v = AggView { transform: s.transform(), size: [800.; 2], copies: vec![] };
            let target =
                HeatTarget { transform: v.transform, surface: Some(s), size: v.size, scale_factor: 1. };
            let field = screen_density(&index, &v, target, &LayerStyle::default().heatmap, 1., false, &never)
                .unwrap();
            field.sample(s.project([0.5, 0.5]).unwrap())
        };
        let mid = peak(0.);
        let side = peak(65.);
        assert!(mid[3] > 180);
        for i in 0..4 {
            assert!(mid[i].abs_diff(side[i]) < 10, "{mid:?} {side:?}");
        }
    }

    #[test]
    fn neighbouring_peaks_merge_smoothly_during_zoom() {
        let index = HeatIndex::new(&set(&[[-0.25, 0.], [0.25, 0.]]), None);
        let style = LayerStyle::default();
        let mut previous = 0;
        for scale in (75..=184).rev() {
            let view = view(f64::from(scale), [0., 0.]);
            let target =
                HeatTarget { transform: view.transform, size: view.size, surface: None, scale_factor: 1. };
            let field = screen_density(&index, &view, target, &style.heatmap, 1., true, &never).unwrap();
            let alpha = field.sample([200., 100.])[3];
            assert!(alpha >= previous && alpha - previous < 10, "{scale} {previous} {alpha}");
            previous = alpha;
        }
        assert!(previous > 200);
    }

    #[test]
    fn kde_peaks_at_the_point_and_is_symmetric() {
        let s = set(&[[0.0, 0.0]]);
        let v = view(100.0, [0.0, 0.0]);
        let fine = HeatIndex::new(&s, None);
        let o = HeatmapOptions { radius_px: 20.0, ..LayerStyle::default().heatmap };
        let r = kde(&fine, &v, &o, 1.0, &never).unwrap();
        assert_eq!((r.w, r.h), (200, 100));
        let alpha = |x: usize, y: usize| r.sample([x as f64 * 2. + 1., y as f64 * 2. + 1.])[3];
        let (cx, cy) = (100, 50);
        assert!(alpha(cx, cy) > 200, "{}", alpha(cx, cy));
        assert!(alpha(cx, cy) >= alpha(cx + 5, cy));
        let (l, rr) = (alpha(cx - 6, cy), alpha(cx + 5, cy));
        assert!(l.abs_diff(rr) < 25, "{l} vs {rr}");
        assert_eq!(alpha(5, 5), 0, "far away is transparent");
        assert!(r.max_density > 0.0);
    }

    #[test]
    fn kde_weights_scale_relative_density() {
        let s = set(&[[-0.5, 0.0], [0.5, 0.0]]);
        let v = view(100.0, [0.0, 0.0]);
        let fine = HeatIndex::new(&s, Some(&[1.0, 4.0]));
        let o = LayerStyle::default().heatmap;
        let r = kde(&fine, &v, &o, 1.0, &never).unwrap();
        let a = |x: usize| r.sample([x as f64 * 2. + 1., 101.]);
        // 100 px/unit, centred at x = 200 px, half resolution: the points are at raster x = 75 and 125.
        // Both are hot enough to be opaque; the denser one sits higher on the colour ramp.
        assert_ne!(a(125), a(75));
        assert!(a(75)[3] > 0 && a(125)[3] > 0);
    }

    #[test]
    fn kde_honours_cancel_and_pan_reuses_the_same_index() {
        let s = set(&(0..1000).map(|i| [i as f64 * 0.001, 0.0]).collect::<Vec<_>>());
        let v = view(100.0, [0.5, 0.0]);
        let fine = HeatIndex::new(&s, None);
        assert!(kde(&fine, &v, &LayerStyle::default().heatmap, 1.0, &|| true).is_none());
        // A pan reuses the index.
        let panned = view(100.0, [0.6, 0.0]);
        assert_eq!(panned.transform.lod_level(), v.transform.lod_level());
        assert!(kde(&fine, &panned, &LayerStyle::default().heatmap, 1.0, &never).is_some());
    }

    #[test]
    fn heat_colour_preserves_hue_as_opacity_falls() {
        let o = LayerStyle::default().heatmap;
        assert_eq!(heat_color(0.01, &o, 1.0), [0; 4]);
        let c = heat_color(1.0, &o, 1.0);
        assert!(c[3] > 200);
        let faded = heat_color(1., &o, 0.35);
        assert_eq!(c[..3], faded[..3]);
        assert!(faded[3] < c[3] && faded[3] > 0);
        assert!(c[2] > c[0]);
        let cool = heat_color(0.15, &o, 1.);
        assert!(cool[0] > cool[2] && cool[3] < c[3]);
    }

    #[test]
    fn heat_extends_across_the_viewport_edge_and_lone_points_stay_cool() {
        let v = view(100., [0., 0.]);
        let grid = HeatIndex::new(&set(&[[-2.05, 0.], [0., 0.]]), None);
        let r = kde(&grid, &v, &LayerStyle::default().heatmap, 1., &never).unwrap();
        let mid = r.sample([200., 100.]);
        assert!(r.sample([0., 100.])[3] > 0);
        assert!(mid[0] > mid[2]);
    }

    #[test]
    fn hex_cell_roundtrip_and_membership() {
        let (cw, scale) = (28.0 / 100.0, 100.0);
        for (i, p) in [[0.12, 0.34], [-1.7, 2.2], [3.3, -0.4], [0.0, 0.0]].iter().enumerate() {
            let c = cell_at(true, cw, scale, *p);
            let ctr = cell_center(true, cw, scale, c);
            // A point is within the hexagon's circumradius of its cell centre.
            let r = cw / SQRT3;
            assert!((p[0] - ctr[0]).hypot(p[1] - ctr[1]) <= r + 1e-9, "{i}");
            assert_eq!(cell_at(true, cw, scale, ctr), c, "centre maps to its own cell");
        }
        let g = cell_at(false, 0.5, 100.0, [1.2, -0.3]);
        assert_eq!(g, (2, -1));
        assert_eq!(cell_center(false, 0.5, 100.0, g), [1.25, -0.25]);
    }

    #[test]
    fn bins_count_every_point_and_aggregate_values() {
        let pts: Vec<Coord> = (0..100).map(|i| [(i % 10) as f64 * 0.01, (i / 10) as f64 * 0.01]).collect();
        let s = set(&pts);
        let w: Vec<f32> = (0..100).map(|i| i as f32).collect();
        let v = view(1000.0, [0.05, 0.05]);
        let o = BinOptions { cell_px: 30.0, ..LayerStyle::default().bins };
        for hex in [true, false] {
            let r = bin(&s, None, &v, hex, &o, &never).unwrap();
            assert_eq!(r.cells.iter().map(|c| c.count).sum::<u32>(), 100, "hex={hex}");
            assert!(r.cells.len() > 1);
            let sum = bin(&s, Some(&w), &v, hex, &BinOptions { value: BinValue::Sum, ..o.clone() }, &never)
                .unwrap();
            assert!((sum.cells.iter().map(|c| c.value).sum::<f64>() - 4950.0).abs() < 1e-6);
            let max = bin(&s, Some(&w), &v, hex, &BinOptions { value: BinValue::Max, ..o.clone() }, &never)
                .unwrap();
            assert_eq!(max.cells.iter().map(|c| c.value).fold(0.0, f64::max), 99.0);
            let mean = bin(&s, Some(&w), &v, hex, &BinOptions { value: BinValue::Mean, ..o.clone() }, &never)
                .unwrap();
            assert!(mean.cells.iter().all(|c| c.value >= c.min && c.value <= c.max));
            // Every cell is found again through the lookup, and classes index the colour list.
            for (i, c) in sum.cells.iter().enumerate() {
                assert_eq!(sum.lookup[&(c.cx, c.cy)], i);
                assert!((c.class as usize) < sum.colors.len());
            }
        }
    }

    #[test]
    fn rotating_the_globe_preserves_bin_classes_and_cluster_membership() {
        let pts = set(&[[0.1, 0.2], [0.102, 0.201], [0.7, 0.6], [0.8, 0.2]]);
        let sample = |centre, flat| {
            let mut c = meridian_map::Camera::new(centre, 3.4, 0, 15);
            c.flat = flat;
            c.update_projection();
            let v = AggView::lattice(crate::camera::Camera::Geo(c));
            let b = bin(&pts, None, &v, true, &LayerStyle::default().bins, &never).unwrap();
            let clusters = cluster(&pts, cluster_level(v.transform.scale[0]), 44., &never).unwrap();
            (
                b.cells.into_iter().map(|c| (c.center, c.class, c.count)).collect::<Vec<_>>(),
                clusters.into_iter().map(|c| (c.xy, c.count)).collect::<Vec<_>>(),
            )
        };
        let base = sample([0., 0.], false);
        assert_eq!(base.0.iter().map(|c| c.2).sum::<u32>(), 4);
        assert_eq!(base, sample([179., 80.], false));
        assert_eq!(base, sample([-140., -65.], true));
    }

    #[test]
    fn hexagons_share_one_cell_across_the_date_line() {
        let pts = set(&[[0.999, 0.], [0.001, 0.]]);
        let view = AggView::lattice(crate::camera::Camera::geo([0., 0.], 2., [640., 480.]));
        let b = bin(&pts, None, &view, true, &LayerStyle::default().bins, &never).unwrap();
        assert_eq!(b.cells.len(), 1);
        assert_eq!(b.cells[0].count, 2);
    }

    #[test]
    fn bin_lattice_is_stable_under_pan() {
        let pts: Vec<Coord> = (0..50).map(|i| [0.3 + i as f64 * 0.002, 0.3]).collect();
        let s = set(&pts);
        let o = LayerStyle::default().bins;
        let a = bin(&s, None, &view(1000.0, [0.35, 0.3]), true, &o, &never).unwrap();
        let b = bin(&s, None, &view(1000.0, [0.351, 0.3]), true, &o, &never).unwrap();
        let ka: Vec<_> = a.cells.iter().map(|c| (c.cx, c.cy, c.count)).collect();
        let kb: Vec<_> = b.cells.iter().map(|c| (c.cx, c.cy, c.count)).collect();
        assert_eq!(ka, kb);
    }

    #[test]
    fn clusters_merge_near_points_and_keep_far_ones_apart() {
        let s = set(&[[0.5, 0.5], [0.5001, 0.5001], [0.9, 0.1], [0.5002, 0.4999]]);
        // scale 2^10: radius 48 px = 0.047 world units.
        let level = cluster_level(1024.0);
        assert_eq!(level, 20);
        let c = cluster(&s, level, 48.0, &never).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c.iter().map(|c| c.count).sum::<u32>(), 4);
        let big = c.iter().find(|c| c.count == 3).unwrap();
        assert_eq!(big.feature, 0);
        assert!(big.bbox.min[0] <= 0.5 && big.bbox.max[0] >= 0.5002);
        // Zoomed in far enough they separate.
        assert_eq!(cluster(&s, cluster_level(1024.0 * 4096.0), 48.0, &never).unwrap().len(), 4);
        // Deterministic.
        assert_eq!(cluster(&s, level, 48.0, &never), Some(c));
    }

    #[test]
    fn cluster_circles_grow_with_count_and_are_capped() {
        assert!(cluster_radius(2) < cluster_radius(50));
        assert_eq!(cluster_radius(10_000_000), 26.0);
        assert_eq!(cluster_radius(1), 5.0);
    }

    #[test]
    fn million_points_heatmap_and_tiles_are_fast_enough() {
        // Not a micro-benchmark: a guard that the O(n) paths stay linear-ish. Release builds
        // do this in well under a second; debug builds get a generous bound.
        let mut s = 99u64;
        let mut rnd = move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as f64 / (1u64 << 31) as f64
        };
        let pts: Vec<Coord> = (0..200_000).map(|_| [rnd(), rnd()]).collect();
        let ps = set(&pts);
        let v = view(512.0, [0.5, 0.5]);
        let t = std::time::Instant::now();
        let fine = HeatIndex::new(&ps, None);
        let r = kde(&fine, &v, &LayerStyle::default().heatmap, 1.0, &never).unwrap();
        assert!(r.max_density > 0.0);
        assert!(t.elapsed().as_secs_f64() < 20.0);
    }
}
