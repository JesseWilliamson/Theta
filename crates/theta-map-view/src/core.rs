//! The panel's mutable state and the logic that does not need a window: camera
//! animation, hit testing, tile bookkeeping and data replacement.

use crate::camera::{Camera, FIT_PADDING, Transform};
use crate::grid::{degree_step, nice_step, tick_label, ticks};
use crate::index::GridIndex;
use crate::lod::LodCache;
use crate::measure_tool::{Measurement, Metric};
use crate::model::{MapFeature, MapLayer};
use crate::world::{Mode, Prepared, WorldFeature, lon_lat_to_world, prepare, world_to_lon_lat};
use meridian_map::{
    engine::{Engine, View},
    momentum::Momentum,
};
use std::sync::Arc;
use std::time::Instant;
use theta_geo::{BBox, Coord, hit_test};

/// Seconds for an animation to cover ~63% of the remaining distance.
const SMOOTHING_S: f64 = 0.085;
/// Animation targets; each frame moves the camera a fraction of the way there.
#[derive(Default)]
pub struct Anim {
    /// Zoom towards this level keeping `anchor` (screen px) fixed.
    pub zoom: Option<(f64, [f64; 2])>,
    /// Fly the viewport centre (world coords) and level.
    pub fly: Option<(Coord, f64)>,
    pub momentum: Momentum,
    pub anchor: Coord,
    last_tick: Option<Instant>,
}

impl Anim {
    /// Whether something is still moving.
    pub fn active(&self) -> bool {
        self.zoom.is_some() || self.fly.is_some() || self.momentum.active()
    }

    /// Stop all animation (the user grabbed the map).
    pub fn cancel(&mut self) {
        self.zoom = None;
        self.fly = None;
        self.momentum.stop();
        self.last_tick = None;
    }
}

/// An in-progress mouse drag.
pub struct Drag {
    pub button: gpui_kit::MouseButton,
    pub rotate: bool,
    pub additive: bool,
    pub box_start: Option<Coord>,
    /// Last pointer position (viewport px).
    pub last: [f64; 2],
    pub moved: bool,
}

impl Drag {
    /// Keep the down position until the pointer clears the click tolerance.
    /// Small tremors cancel out and the first drag includes the entire displacement.
    pub fn advance(&mut self, p: Coord) -> Option<Coord> {
        let delta = [p[0] - self.last[0], p[1] - self.last[1]];
        if !self.moved && delta[0].hypot(delta[1]) < 3. {
            return None;
        }
        self.moved = true;
        self.last = p;
        Some(delta)
    }
}

/// A hover card pinned by a click.
#[derive(Clone, Copy)]
pub struct Pinned {
    /// Feature index.
    pub feature: usize,
    /// Map-space anchor, independent of the camera or viewport.
    pub world: Coord,
}

/// A data set projected, indexed and summarised, ready to install. Building it is the
/// expensive part of showing a result (reprojection, the grid index, column statistics),
/// so the panel does it on a worker thread.
pub struct Built {
    pub(crate) prepared: Arc<Prepared>,
    pub(crate) index: Arc<GridIndex>,
    layers: Vec<MapLayer>,
    layer_counts: Vec<usize>,
    pub(crate) source: Arc<Vec<MapFeature>>,
    stats: Vec<Vec<crate::layers::ColStat>>,
}

/// Project `features` and index them.
pub fn build(layers: Vec<MapLayer>, features: Arc<Vec<MapFeature>>) -> Built {
    let prepared = prepare(&features);
    let boxes: Vec<BBox> = prepared.features.iter().map(|f| f.bbox).collect();
    let index = Arc::new(GridIndex::new(&boxes));
    let mut layer_counts = vec![0; layers.len()];
    for f in &prepared.features {
        if let Some(c) = layer_counts.get_mut(f.layer) {
            *c += 1;
        }
    }
    let stats = layers
        .iter()
        .enumerate()
        .map(|(i, l)| crate::layers::column_stats(l, i, &prepared, &features))
        .collect();
    Built { prepared: Arc::new(prepared), index, layers, layer_counts, source: features, stats }
}

/// Everything the panel and its paint code share.
pub struct Core {
    /// The data in world space.
    pub prepared: Arc<Prepared>,
    /// Grid index over feature boxes.
    pub index: Arc<GridIndex>,
    /// The original features (properties, source CRS).
    pub source: Arc<Vec<MapFeature>>,
    /// Layers as given.
    pub layers: Vec<MapLayer>,
    /// Features per layer.
    pub layer_counts: Vec<usize>,
    pub engine: Option<Engine>,
    pub background: [f32; 3],
    pub pixel_ratio: f32,
    pub image: Option<(meridian_map::Camera, Arc<gpui_kit::RenderImage>)>,
    pub error: Option<String>,
    pub native_cache: (usize, usize),
    pub path: String,
    pub clock: Instant,
    pub flat: bool,
    pub camera: Camera,
    /// Whether paint has reported a real viewport size yet.
    pub size_known: bool,
    /// Fit the data on the next paint.
    pub pending_fit: bool,
    fitted_view: Option<Transform>,
    sidebar_open: bool,
    /// Simplification cache.
    pub lod: LodCache,
    /// Animation targets.
    pub anim: Anim,
    /// Hovered feature (index into `prepared.features`).
    pub hover: Option<usize>,
    /// Back-to-front order of the individual markers in the displayed frame.
    pub drawn_markers: Vec<(usize, Coord)>,
    /// Feature indices, including all geometries when selected from a grid row.
    pub selected: std::collections::BTreeSet<usize>,
    /// Pinned card.
    pub pinned: Option<Pinned>,
    /// Pointer position in viewport px while over the map.
    pub pointer: Option<[f64; 2]>,
    /// Active drag.
    pub drag: Option<Drag>,
    /// Measure tool on.
    pub measuring: bool,
    /// Measure tool state.
    pub measure: Measurement,
    pub basemap_info: crate::basemap::Basemap,
    /// Whether the last paint drew the graticule/grid (so labels are shown).
    pub grid_shown: bool,
    pub(crate) basemap_draws: usize,
    /// Paint timing since the last `take_paint_stats`: frames, total ms, max ms.
    pub paint_stats: (u32, f64, f64),
    /// Layer model runtime: colours, tiles, aggregation results (see `layerstate.rs`).
    pub ls: crate::layerstate::LayerState,
}

impl Core {
    pub fn view(&self) -> Option<View> {
        let Camera::Geo(camera) = self.camera else { return None };
        let destination = self.anim.zoom.map(|(z, [x, y])| {
            let mut c = camera;
            c.zoom(z - c.z, x, y);
            c
        });
        Some(View {
            camera,
            destination,
            theme: self.basemap_info.meridian_theme(),
            pixel_ratio: self.pixel_ratio,
            background: self.background,
        })
    }
    pub fn displayed(&self) -> Camera {
        if let Camera::Geo(v) = self.camera
            && let Some((c, _)) = &self.image
        {
            // Until the next frame arrives, centre the old image and its
            // features together in the resized viewport.
            return Camera::Geo(meridian_map::Camera { w: v.w, h: v.h, ..*c });
        }
        self.camera
    }
    /// An empty core.
    pub fn new(template: String) -> Self {
        Core {
            prepared: Arc::new(prepare(&[])),
            index: Arc::new(GridIndex::new(&[])),
            source: Arc::new(Vec::new()),
            layers: Vec::new(),
            layer_counts: Vec::new(),
            camera: Camera::fit(Mode::Geographic, None, [800.0, 400.0]),
            clock: Instant::now(),
            engine: None,
            background: [0.; 3],
            image: None,
            error: None,
            path: template,
            native_cache: (0, 0),
            pixel_ratio: 1.,
            flat: false,
            size_known: false,
            pending_fit: false,
            fitted_view: None,
            sidebar_open: false,
            lod: LodCache::default(),
            anim: Anim::default(),
            hover: None,
            drawn_markers: Vec::new(),
            selected: Default::default(),
            pinned: None,
            pointer: None,
            drag: None,
            measuring: false,
            measure: Measurement::new(Metric::Geodesic),
            basemap_info: crate::basemap::builtins().remove(0),
            grid_shown: false,
            basemap_draws: 0,
            paint_stats: (0, 0.0, 0.0),
            ls: crate::layerstate::LayerState::default(),
        }
    }

    /// Replace the content; the camera fits on the next paint. Builds on the calling thread:
    /// the panel uses [`build`] on a worker and [`Core::install`] instead.
    pub fn set_features(&mut self, layers: Vec<MapLayer>, features: Vec<MapFeature>) {
        let built = build(layers, Arc::new(features));
        self.install(built);
    }

    /// Take over a prepared data set (cheap; the heavy work was done in [`build`]).
    pub fn install(&mut self, b: Built) {
        self.prepared = b.prepared;
        self.index = b.index;
        self.layer_counts = b.layer_counts;
        self.layers = b.layers;
        self.source = b.source;
        self.lod.clear();
        self.ls.stats = b.stats;
        self.reset_layer_state();
        self.anim.cancel();
        self.hover = None;
        self.pinned = None;
        self.selected.clear();
        self.drawn_markers.clear();
        self.drag = None;
        self.measure = Measurement::new(self.metric());
        self.measuring = false;
        let size = self.camera.size();
        // A query without geometry must not take the user back to the home view.
        self.fitted_view = None;
        self.pending_fit = !self.is_empty();
        if self.pending_fit || self.camera.mode() != self.prepared.mode {
            self.camera = self.fit_camera(false, size);
        }
    }

    pub fn resize_map(&mut self, size: Coord, sidebar_open: bool) {
        let toggled = self.sidebar_open != sidebar_open;
        self.sidebar_open = sidebar_open;
        let refit = toggled && self.fitted_view == Some(self.camera.transform()) && !self.anim.active();
        self.camera.set_size(size);
        if self.pending_fit || refit {
            self.pending_fit = false;
            self.camera = self.fit_camera(false, size);
            self.fitted_view = Some(self.camera.transform());
        }
        self.size_known = true;
    }

    /// Drop all content.
    pub fn clear(&mut self) {
        self.set_features(Vec::new(), Vec::new());
        self.pending_fit = false;
    }

    /// Measuring metric for the current mode.
    pub fn metric(&self) -> Metric {
        match self.prepared.mode {
            Mode::Geographic => Metric::Geodesic,
            Mode::Planar => Metric::Planar,
        }
    }

    /// True when there is nothing to draw.
    pub fn is_empty(&self) -> bool {
        self.prepared.features.is_empty()
    }

    /// Is the feature's layer visible?
    pub fn layer_visible(&self, f: &WorldFeature) -> bool {
        self.layers.get(f.layer).is_none_or(|l| l.visible)
    }

    pub(crate) fn surface(&self) -> Option<crate::projection::Surface> {
        match self.camera {
            Camera::Geo(c) if c.globe => Some(crate::projection::Surface::new(c)),
            _ => None,
        }
    }

    pub(crate) fn view_transform(&self) -> Transform {
        self.surface().map_or_else(|| self.camera.transform(), |s| s.transform())
    }

    pub(crate) fn project_world(&self, w: Coord) -> Option<Coord> {
        self.surface().map_or_else(|| Some(self.camera.transform().apply(w)), |s| s.project(w))
    }

    pub(crate) fn pointer_world(&self, p: Coord) -> Option<Coord> {
        self.surface().map_or_else(
            || Some(self.camera.transform().invert(p)),
            |s| {
                s.unproject(p).map(|mut w| {
                    w[0] += (s.transform().center[0] - w[0]).round();
                    w
                })
            },
        )
    }

    pub(crate) fn toggle_projection(&mut self) {
        let Camera::Geo(c) = &mut self.camera else { return };
        self.anim.cancel();
        self.flat = !self.flat;
        c.flat = self.flat;
        c.update_projection();
        self.hover = None;
    }

    pub(crate) fn on_marker(&self, id: usize, at: Coord, p: Coord) -> bool {
        let r = f64::from(self.ls.radius_of[id]);
        let dx = p[0] - at[0];
        let dy = p[1] - at[1];
        if self.style(self.prepared.features[id].layer).points.pins {
            let r = r + 1.5;
            dx.hypot(dy + r * 1.65) <= r + 2. || (dy <= 3. && dy >= -1.65 * r && dx.abs() <= 3. - dy * 0.6)
        } else {
            dx.hypot(dy) <= r.max(7.)
        }
    }

    fn pick_margin(&self) -> f64 {
        self.layers
            .iter()
            .filter_map(|l| l.style.as_ref())
            .filter(|s| s.kind.can_tile())
            .map(|s| {
                let r = f64::from(s.points.radius_by.as_ref().map_or(s.points.radius_px, |by| by.max_px));
                if s.points.pins { (r + 1.5) * 2.65 + 2. } else { r }
            })
            .fold(10., f64::max)
    }

    fn card_projection(camera: Camera, mut at: Coord) -> Option<Coord> {
        if let Camera::Geo(c) = camera {
            if c.globe {
                return crate::projection::Surface::new(c).project(at);
            }
            at[0] += (c.x - at[0]).round();
        }
        Some(camera.transform().apply(at))
    }

    pub fn card_anchor(&self, feature: usize, p: Coord) -> Option<Pinned> {
        let f = self.prepared.features.get(feature)?;
        let camera = self.displayed();
        let world = if f.kinds.points && !f.kinds.lines && !f.kinds.polygons {
            // A MultiPoint can have members on opposite hemispheres.
            let mut closest = None;
            let mut distance = f64::INFINITY;
            crate::world::for_each_part(&f.geom, &mut |part| {
                if let crate::world::Part::Point(c) = part
                    && let Some(screen) = Self::card_projection(camera, c)
                {
                    let d = (screen[0] - p[0]).hypot(screen[1] - p[1]);
                    if d < distance {
                        distance = d;
                        closest = Some(c);
                    }
                }
            });
            closest?
        } else if self.kind(f.layer) == crate::LayerKind::Points {
            f.bbox.center()
        } else if let Camera::Geo(c) = camera
            && c.globe
        {
            crate::projection::Surface::new(c).unproject(p)?
        } else {
            camera.transform().invert(p)
        };
        Some(Pinned { feature, world })
    }

    pub fn card_screen(&self, pinned: Pinned) -> Option<Coord> {
        let f = self.prepared.features.get(pinned.feature)?;
        if !self.layer_visible(f) {
            return None;
        }
        let camera = self.displayed();
        let mut p = Self::card_projection(camera, pinned.world)?;
        let [w, h] = camera.size();
        if !(0.0..w).contains(&p[0]) || !(0.0..h).contains(&p[1]) {
            return None;
        }
        if self.style(f.layer).points.pins
            && f.kinds.points
            && (self.kind(f.layer).can_tile() || self.kind(f.layer) == crate::LayerKind::Clusters)
        {
            p[1] -= 1.65 * (f64::from(self.ls.radius_of[pinned.feature]) + 1.5);
        }
        Some(p)
    }

    fn surface_hit_at(&self, p: Coord) -> Option<usize> {
        if let Some((_, c)) = self.cluster_under(p) {
            return (c.count == 1).then_some(c.feature as usize);
        }
        let surface = self.surface()?;
        let margin = self.pick_margin().max(32.);
        let at = surface.unproject(p).or_else(|| surface.unproject([p[0], p[1] + margin]))?;
        let mut query = BBox { min: at, max: at };
        for i in 0..16 {
            let a = i as f64 * std::f64::consts::TAU / 16.0;
            let Some(mut w) = surface.unproject([p[0] + margin * a.cos(), p[1] + margin * a.sin()]) else {
                query = surface.bounds();
                break;
            };
            w[0] += (at[0] - w[0]).round();
            query = query.union(BBox { min: w, max: w });
        }
        let mut ids = Vec::new();
        let mut candidates = Vec::new();
        for k in -1..=1 {
            let k = f64::from(k);
            self.index.query_into(
                &BBox { min: [query.min[0] + k, query.min[1]], max: [query.max[0] + k, query.max[1]] },
                &mut ids,
            );
            candidates.extend_from_slice(&ids);
        }
        candidates.sort_unstable();
        candidates.dedup();
        let mut best = None;
        // Use the same clipped paths as painting: hidden vertices must never bridge
        // across the front hemisphere in the hit test.
        for id in candidates {
            let id = id as usize;
            let f = &self.prepared.features[id];
            if !self.layer_visible(f)
                || self.kind(f.layer).is_aggregate()
                || self.kind(f.layer).is_overlay()
                || !self.kept_in_tiles(id)
            {
                continue;
            }
            let mut hit = false;
            let tolerance = f64::from(self.ls.radius_of.get(id).copied().unwrap_or(5.0)).max(5.0);
            if self.kind(f.layer) == crate::LayerKind::Points && !f.kinds.points {
                hit = surface
                    .project(f.bbox.center())
                    .is_some_and(|q| (q[0] - p[0]).hypot(q[1] - p[1]) <= tolerance);
            } else {
                crate::world::for_each_part(&f.geom, &mut |part| match part {
                    crate::world::Part::Point(c) => {
                        hit |= surface.project(c).is_some_and(|q| self.on_marker(id, q, p));
                    }
                    crate::world::Part::Line(line) => {
                        for line in surface.line(line) {
                            hit |= hit_test(&theta_geo::Geometry::LineString(line), &|c| c, p, 5.0);
                        }
                    }
                    crate::world::Part::Polygon(rings) => {
                        let rings: Vec<_> = rings.iter().map(|r| surface.ring(r)).collect();
                        if rings.first().is_some_and(|r| r.len() >= 3) {
                            hit |= hit_test(&theta_geo::Geometry::Polygon(rings), &|c| c, p, 3.0);
                        }
                    }
                });
            }
            if hit {
                let rank = if f.kinds.points {
                    2
                } else if f.kinds.lines {
                    1
                } else {
                    0
                };
                if best.is_none_or(|b| (rank, id) > b) {
                    best = Some((rank, id));
                }
            }
        }
        best.map(|(_, id)| id)
    }

    /// A camera framing the data (the visible layers when `visible_only`, falling back to
    /// everything), along the shortest longitude arc so antimeridian data is not spread
    /// across the world.
    pub fn fit_camera(&self, visible_only: bool, size: [f64; 2]) -> Camera {
        let feats = &self.prepared.features;
        let shown = feats.iter().filter(|f| !visible_only || self.layer_visible(f)).map(|f| f.bbox);
        let mut camera = if visible_only && feats.iter().all(|f| !self.layer_visible(f)) {
            Camera::fit_boxes(self.prepared.mode, feats.iter().map(|f| f.bbox), size, FIT_PADDING)
        } else {
            Camera::fit_boxes(self.prepared.mode, shown, size, FIT_PADDING)
        };
        if let Camera::Geo(c) = &mut camera {
            c.flat = self.flat;
            c.update_projection();
        }
        camera
    }

    pub fn box_zoom(&mut self, a: Coord, b: Coord) {
        let width = (a[0] - b[0]).abs();
        let height = (a[1] - b[1]).abs();
        if width.min(height) < 4. {
            return;
        }
        let mut target = self.displayed();
        match &mut target {
            Camera::Geo(c) => c.box_zoom(a, b),
            Camera::Planar(_) => {
                let [w, h] = target.size();
                let center = target.unproject([(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5]);
                target.zoom_around([w * 0.5, h * 0.5], (w / width).min(h / height).log2());
                target.center_on(center);
            }
        }
        if target.level() > self.displayed().level() {
            self.fly_to(&target);
        }
    }

    /// Fit everything, animated.
    pub fn fit_all(&mut self) {
        let target = self.fit_camera(true, self.camera.size());
        self.fly_to(&target);
    }

    pub fn fly_to(&mut self, target: &Camera) {
        self.anim.cancel();
        // A target below the minimum zoom (the window was resized since) could never be
        // reached and would keep the animation running forever.
        let (lo, hi) = self.camera.level_limits();
        self.anim.fly = Some((target.center_world(), target.level().clamp(lo, hi)));
    }

    /// Zoom by `delta` levels around `anchor` (viewport px), smoothly. Repeated calls
    /// accumulate on the pending target so fast wheel spins feel continuous.
    pub fn zoom_by(&mut self, delta: f64, anchor: [f64; 2]) {
        self.anim.momentum.stop();
        let (lo, hi) = self.camera.level_limits();
        self.anim.fly = None;
        let base = self.anim.zoom.map_or(self.camera.level(), |(t, _)| t);
        self.anim.zoom = Some(((base + delta).clamp(lo, hi), anchor));
    }

    /// Pan the viewport by a screen delta in the direction the *viewport* moves.
    pub fn nudge(&mut self, dx: f64, dy: f64) {
        let mut target = self.camera;
        target.pan_by(-dx, -dy);
        self.fly_to(&target);
    }

    pub fn pointer_coord(&self, p: Coord) -> Option<Coord> {
        let camera = self.displayed();
        if let Camera::Geo(c) = camera
            && c.globe
        {
            return crate::projection::Surface::new(c).unproject(p).map(world_to_lon_lat);
        }
        let result = camera.unproject(p);
        result.iter().all(|v| v.is_finite()).then_some(result)
    }

    pub fn motion(&mut self, p: Coord, delta: Coord, rotate: bool) {
        let [dx, dy] = delta;
        match &mut self.camera {
            Camera::Geo(c) if rotate => c.rotate(dx, dy),
            Camera::Geo(c) => c.drag(p[0], p[1], dx, dy),
            Camera::Planar(_) => self.camera.pan_by(dx, dy),
        }
        self.hover = None;
    }

    /// Advance animations; true while more frames are needed.
    pub fn step_anim(&mut self, now: Instant) -> bool {
        if !self.anim.active() {
            self.anim.last_tick = None;
            return false;
        }
        let dt =
            self.anim.last_tick.map_or(0.016, |t| now.duration_since(t).as_secs_f64()).clamp(0.001, 0.05);
        self.anim.last_tick = Some(now);
        if self.anim.momentum.active() {
            let [dx, dy] = self.anim.momentum.advance(dt);
            match &mut self.camera {
                Camera::Geo(c) if self.anim.momentum.rotating => c.rotate(dx, dy),
                Camera::Geo(c) => c.glide(self.anim.anchor, dx, dy),
                Camera::Planar(_) => self.camera.pan_by(dx, dy),
            }
        }
        let k = 1.0 - (-dt / SMOOTHING_S).exp();
        let size = self.camera.size();
        if let Some((target, anchor)) = self.anim.zoom {
            let d = target - self.camera.level();
            if d.abs() < 0.002 {
                self.camera.zoom_around(anchor, d);
                self.anim.zoom = None;
            } else {
                self.camera.zoom_around(anchor, d * k);
            }
        }
        if let Some((center, level)) = self.anim.fly {
            let d = level - self.camera.level();
            let mut center = center;
            if let Camera::Geo(c) = self.camera {
                center[0] += (c.x - center[0]).round();
            }
            let mid = [size[0] / 2.0, size[1] / 2.0];
            let t = self.camera.transform();
            let px = ((center[0] - t.center[0]) * t.scale[0]).hypot((center[1] - t.center[1]) * t.scale[1]);
            if d.abs() < 0.002 && px < 0.3 {
                self.camera.zoom_around(mid, d);
                self.camera.center_on(center);
                self.anim.fly = None;
            } else {
                self.camera.zoom_around(mid, d * k);
                let t = self.camera.transform();
                self.camera.center_on([
                    t.center[0] + (center[0] - t.center[0]) * k,
                    t.center[1] + (center[1] - t.center[1]) * k,
                ]);
            }
        }
        if !self.anim.active() {
            self.anim.last_tick = None;
        }
        self.anim.active()
    }

    /// The world copies (whole-world offsets `k`: the data's x range is `[k, k + 1]`) in which
    /// features are drawn, each with the query rectangle in *data* space that finds the features
    /// to paint there.
    ///
    /// Zoomed out far enough, the viewport is wider than one world and the basemap repeats
    /// sideways. Features do not: each is drawn once, in the copy centred on the camera (see
    /// [`copy_window`]). A feature that straddles an edge of that window (a polygon over the
    /// antimeridian) can show at both ends of it, which is how it stays in one piece.
    pub fn copy_queries(&self, t: &Transform, size: [f64; 2], margin_px: f64) -> Vec<(f64, BBox)> {
        if self.prepared.mode == Mode::Planar {
            let r = t.world_rect(size, margin_px);
            return vec![(0.0, r)];
        }
        let r = self.surface().map_or_else(|| t.world_rect(size, margin_px), |s| s.bounds());
        let w = self.surface().map_or_else(|| copy_window(t), |s| copy_window(&s.transform()));
        let (x0, x1) = (r.min[0].max(w[0]), r.max[0].min(w[1]));
        if x0 > x1 {
            return Vec::new();
        }
        let (a, b) = ((x0.floor() as i64 - 1).max(-4), (x1.floor() as i64 + 1).min(4));
        (a..=b)
            .filter_map(|k| {
                let k = k as f64;
                // Data space is `[0, 1]` wide: copies that cannot reach it hold nothing.
                (x1 - k >= 0.0 && x0 - k <= 1.0)
                    .then(|| (k, BBox { min: [x0 - k, r.min[1]], max: [x1 - k, r.max[1]] }))
            })
            .collect()
    }

    /// The top-most feature under `p` (viewport px), if any.
    pub fn hit_at(&mut self, p: Coord) -> Option<usize> {
        let next = self.camera;
        self.camera = self.displayed();
        let hit = self.hit_displayed(p);
        self.camera = next;
        hit
    }
    fn hit_displayed(&mut self, p: Coord) -> Option<usize> {
        // Query the same projected tips that were painted, including MultiPoints,
        // cluster singles and pins crossing tile boundaries.
        if let Some(&(id, _)) = self.drawn_markers.iter().rev().find(|&&(id, tip)| {
            (tip[0] - p[0]).abs() <= 44.
                && self.layer_visible(&self.prepared.features[id])
                && self.on_marker(id, tip, p)
        }) {
            return Some(id);
        }
        if self.surface().is_some() {
            return self.surface_hit_at(p);
        }
        if let Some((_, c)) = self.cluster_under(p) {
            return (c.count == 1).then_some(c.feature as usize);
        }
        let t = self.camera.transform();
        let level = t.lod_level();
        let w = t.invert(p);
        let margin = self.pick_margin();
        let reach = if t.axis_aligned() {
            margin / t.scale[0].abs()
        } else {
            [-margin, margin]
                .into_iter()
                .map(|dy| {
                    let q = t.invert([p[0] + margin, p[1] + dy]);
                    (q[0] - w[0]).hypot(q[1] - w[1])
                })
                .fold(0., f64::max)
        };
        let window = copy_window(&t);
        let ks: Vec<f64> = match self.prepared.mode {
            Mode::Planar => vec![0.0],
            Mode::Geographic => {
                // The copies under the pointer (it may be a few worlds from the camera when the
                // map is zoomed far out); `drawn_at` then keeps only those that are painted.
                let (a, b) = ((w[0] - reach).floor() as i64 - 1, (w[0] + reach).ceil() as i64);
                (a.max(-6)..=b.min(6)).map(|k| k as f64).collect()
            }
        };
        let mut best: Option<(u8, usize)> = None;
        let mut ids = Vec::new();
        for k in ks {
            let c = [w[0] - k, w[1]];
            let rect = BBox { min: [c[0] - reach, c[1] - reach], max: [c[0] + reach, c[1] + reach] };
            self.index.query_into(&rect, &mut ids);
            for &id in &ids {
                let id = id as usize;
                let f = &self.prepared.features[id];
                if !self.layer_visible(f)
                    || self.kind(f.layer).is_aggregate()
                    || self.kind(f.layer).is_overlay()
                    || !self.kept_in_tiles(id)
                {
                    continue;
                }
                if self.prepared.mode == Mode::Geographic && !drawn_at(&f.bbox, k, window) {
                    continue; // that copy is not painted: nothing to hit there
                }
                let (rank, tol): (u8, f64) = if f.kinds.points {
                    (2, 7.0)
                } else if f.kinds.lines {
                    (1, 5.0)
                } else {
                    (0, 3.0)
                };
                if best.is_some_and(|b| (rank, id) <= b) {
                    continue;
                }
                let project = |c: Coord| t.apply([c[0] + k, c[1]]);
                if f.kinds.points && !f.kinds.lines && !f.kinds.polygons {
                    crate::world::for_each_part(&f.geom, &mut |part| {
                        if let crate::world::Part::Point(c) = part
                            && self.on_marker(id, project(c), p)
                        {
                            best = Some((rank, id));
                        }
                    });
                    continue;
                }
                if self.kind(f.layer) == crate::LayerKind::Points {
                    if self.on_marker(id, project(f.bbox.center()), p) {
                        best = Some((rank, id));
                    }
                    continue;
                }
                let tiny = {
                    let (bw, bh) = (f.bbox.width() * t.scale[0].abs(), f.bbox.height() * t.scale[1].abs());
                    bw < 1.0 && bh < 1.0
                };
                let geom = self.lod.pick(level, id, &f.geom, f.vertices);
                let tol = if tiny { tol.max(5.0) } else { tol };
                if hit_test(&geom, &project, p, tol) {
                    best = Some((rank, id));
                }
            }
        }
        best.map(|(_, id)| id)
    }

    /// Feature indices that belong to `row`.
    pub fn features_of_row(&self, row: usize) -> Vec<usize> {
        self.prepared.features.iter().enumerate().filter(|(_, f)| f.row == row).map(|(i, _)| i).collect()
    }

    pub fn select_feature(&mut self, id: usize, additive: bool, point: Coord) -> bool {
        if !additive {
            self.selected.clear();
        }
        if !self.selected.insert(id) {
            self.selected.remove(&id);
            self.pinned = None;
            return false;
        }
        self.pinned = self.card_anchor(id, point);
        true
    }

    /// Highlight a row, optionally flying to it.
    pub fn select_row(&mut self, row: Option<usize>, zoom_to: bool) {
        self.selected.clear();
        self.pinned = None;
        let Some(row) = row else { return };
        let ids = self.features_of_row(row);
        self.selected.extend(ids.iter().copied());
        if !zoom_to {
            return;
        }
        let Some(bbox) = ids.iter().map(|i| self.prepared.features[*i].bbox).reduce(BBox::union) else {
            return;
        };
        let boxes = ids.iter().map(|i| self.prepared.features[*i].bbox);
        let mut target = Camera::fit_boxes(self.prepared.mode, boxes, self.camera.size(), 60.0);
        // Do not zoom in past useful detail for a lone point, and never zoom *out*
        // on a point that is already comfortably visible.
        let is_point = self.prepared.mode == Mode::Geographic && bbox.width() == 0.0 && bbox.height() == 0.0;
        if is_point {
            let want = target.level().min(self.camera.level().max(12.0));
            let d = want - target.level();
            target.zoom_around([self.camera.size()[0] / 2.0, self.camera.size()[1] / 2.0], d);
            let ctr = bbox.min;
            target.center_on(ctr);
        }
        self.fly_to(&target);
    }

    /// Screen position of a coordinate in the data's own space as the measure tool stores it.
    pub fn measure_screen(&self, c: Coord) -> Option<[f64; 2]> {
        if self.surface().is_some() {
            self.project_world(crate::world::geographic_world(c))
        } else {
            Some(self.camera.project(c))
        }
    }

    /// The pointer position as the measure tool stores coordinates.
    pub fn measure_coord_at(&self, p: [f64; 2]) -> Option<Coord> {
        self.pointer_coord(p)
    }
}

/// The half-open world-x window `[start, end)` holding the single copy of the data that is
/// drawn and hit-tested: one world width centred on the camera.
pub fn copy_window(t: &Transform) -> [f64; 2] {
    [t.center[0] - 0.5, t.center[0] + 0.5 - 1e-9]
}

/// Whether the copy of a feature with `bbox` shifted by `k` worlds reaches into `window`.
/// A point is in exactly one copy; the window is half open so one on its edge is not in two.
pub fn drawn_at(bbox: &BBox, k: f64, window: [f64; 2]) -> bool {
    bbox.max[0] + k >= window[0] && bbox.min[0] + k <= window[1]
}

/// One graticule / grid line with its label.
pub struct GridLine {
    /// Position along the perpendicular axis, viewport px.
    pub at: f64,
    /// Label.
    pub label: String,
    /// The world axis (value 0) gets drawn stronger.
    pub axis: bool,
}

/// Lines to draw behind features when there is no basemap.
pub struct GridSpec {
    /// Vertical lines (x positions).
    pub vertical: Vec<GridLine>,
    /// Horizontal lines (y positions).
    pub horizontal: Vec<GridLine>,
}

/// Graticule (geographic) or grid (planar) for the camera, roughly 90px apart.
pub fn grid_spec(camera: &Camera) -> GridSpec {
    let size = camera.size();
    let t = camera.transform();
    let rect = t.world_rect(size, 0.0);
    let target = 90.0;
    match camera.mode() {
        Mode::Planar => {
            let step = nice_step(target / t.scale[0].abs());
            let xs = ticks(rect.min[0], rect.max[0], step, 120);
            let ys = ticks(rect.min[1], rect.max[1], step, 120);
            GridSpec {
                vertical: xs
                    .iter()
                    .map(|x| GridLine {
                        at: t.apply([*x, 0.0])[0],
                        label: tick_label(*x, step),
                        axis: *x == 0.0,
                    })
                    .collect(),
                horizontal: ys
                    .iter()
                    .map(|y| GridLine {
                        at: t.apply([0.0, *y])[1],
                        label: tick_label(*y, step),
                        axis: *y == 0.0,
                    })
                    .collect(),
            }
        }
        Mode::Geographic => {
            let (nw, se) =
                (world_to_lon_lat([rect.min[0], rect.min[1]]), world_to_lon_lat([rect.max[0], rect.max[1]]));
            let (lon0, lon1) = (nw[0], se[0]);
            let (lat0, lat1) = (se[1].min(nw[1]), se[1].max(nw[1]));
            let lon_step = degree_step(lon1 - lon0, size[0], target).max(1e-6);
            let lat_step = degree_step(lat1 - lat0, size[1], target).max(1e-6);
            GridSpec {
                vertical: ticks(lon0, lon1, lon_step, 120)
                    .iter()
                    .map(|lon| GridLine {
                        at: t.apply(lon_lat_to_world([*lon, 0.0]))[0],
                        label: tick_label(wrap(*lon), lon_step),
                        axis: *lon == 0.0,
                    })
                    .collect(),
                horizontal: ticks(lat0, lat1, lat_step, 120)
                    .iter()
                    .map(|lat| GridLine {
                        at: t.apply(lon_lat_to_world([0.0, *lat]))[1],
                        label: tick_label(*lat, lat_step),
                        axis: *lat == 0.0,
                    })
                    .collect(),
            }
        }
    }
}

fn wrap(lon: f64) -> f64 {
    theta_geo::wrap_lon(lon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use theta_geo::{Feature, Geometry};

    fn pt(x: f64, y: f64, row: usize) -> MapFeature {
        MapFeature {
            feature: Feature::new(Geometry::Point(Some([x, y])), Some(4326)),
            row,
            label: None,
            properties: vec![],
            values: vec![],
            layer: 0,
        }
    }

    fn core_with(features: Vec<MapFeature>) -> Core {
        core_with_size(features, [800.0, 600.0])
    }

    fn core_with_size(features: Vec<MapFeature>, size: [f64; 2]) -> Core {
        let mut c = Core::new("test.pmtiles".into());
        c.set_features(vec![MapLayer::new("geom", vec![])], features);
        c.camera.set_size(size);
        c.camera = Camera::fit(c.prepared.mode, c.prepared.bbox, size);
        c
    }

    #[test]
    fn docking_refits_the_initial_bounds_and_preserves_manual_views() {
        let mut c = core_with(vec![pt(10., 50., 0), pt(10.5, 50., 1)]);
        let wide = [1200., 600.];
        let narrow = [810., 600.];
        c.resize_map(wide, false);
        let initial = c.camera.transform();
        c.resize_map(narrow, true);
        assert!(c.camera.transform().scale[0] < initial.scale[0]);
        for lon in [10., 10.5] {
            let x = c.camera.project([lon, 50.])[0];
            assert!((39.9..=narrow[0] - 39.9).contains(&x));
        }
        c.resize_map(wide, false);
        assert_eq!(c.camera.transform(), initial);
        c.nudge(100., 60.);
        let manual = c.camera.transform();
        c.resize_map(narrow, true);
        assert_eq!(c.camera.transform().center, manual.center);
        assert_eq!(c.camera.transform().scale, manual.scale);
    }

    #[test]
    fn hover_finds_point_under_pointer_and_misses_elsewhere() {
        let mut c = core_with(vec![pt(10.0, 50.0, 0), pt(10.5, 50.2, 1)]);
        let s = c.camera.project([10.5, 50.2]);
        assert_eq!(c.hit_at(s).map(|i| c.prepared.features[i].row), Some(1));
        assert_eq!(c.hit_at([s[0] + 40.0, s[1] + 40.0]), None);
    }

    #[test]
    fn overlapping_pins_pick_the_front_tip_even_with_reversed_input_order() {
        let mut c = core_with(vec![pt(0., -1., 0), pt(0., 1., 1)]);
        c.update_style(0, |s| {
            s.points.pins = true;
            s.points.radius_px = 9.;
        });
        c.drawn_markers = vec![(0, [400., 308.]), (1, [400., 300.])];
        crate::scene::sort_markers(&mut c.drawn_markers);
        assert_eq!(c.hit_at([400., 286.]), Some(0));
        c.drawn_markers.reverse();
        assert_eq!(c.hit_at([400., 286.]), Some(1));
    }

    #[test]
    fn pin_head_is_pickable_and_popup_follows_the_displayed_globe() {
        let mut c = core_with(vec![pt(0., 0., 0)]);
        c.update_style(0, |s| {
            s.points.pins = true;
            s.points.radius_px = 10.;
        });
        for zoom in [10., 2.] {
            c.camera = Camera::geo([0., 0.], zoom, [800., 600.]);
            let head = [400., 281.];
            assert_eq!(c.hit_at(head), Some(0));
            assert_eq!(c.hit_at([400., 318.]), None);
            c.pinned = c.card_anchor(0, head);
            let before = c.card_screen(c.pinned.unwrap()).unwrap();
            c.motion([430., 300.], [30., 0.], false);
            let after = c.card_screen(c.pinned.unwrap()).unwrap();
            assert!((after[0] - before[0]).abs() > 10.);
            assert!((after[0] - c.camera.project([0., 0.])[0]).abs() < 0.01);
        }
        c.camera = Camera::geo([180., 0.], 2., [800., 600.]);
        assert!(c.card_screen(c.pinned.unwrap()).is_none());
        c.camera = Camera::geo([0., 0.], 2., [800., 600.]);
        assert!(c.card_screen(c.pinned.unwrap()).is_some());
        c.toggle_projection();
        assert!(c.card_screen(c.pinned.unwrap()).is_some());
        c.layers[0].visible = false;
        assert!(c.card_screen(c.pinned.unwrap()).is_none());
    }

    #[test]
    fn hidden_layers_are_not_hit() {
        let mut c = core_with(vec![pt(10.0, 50.0, 0), pt(10.5, 50.2, 1)]);
        let s = c.camera.project([10.0, 50.0]);
        c.layers[0].visible = false;
        assert_eq!(c.hit_at(s), None);
    }

    #[test]
    fn points_win_over_polygons_beneath() {
        let poly = MapFeature {
            feature: Feature::new(
                Geometry::Polygon(vec![vec![
                    [9.0, 49.0],
                    [11.0, 49.0],
                    [11.0, 51.0],
                    [9.0, 51.0],
                    [9.0, 49.0],
                ]]),
                Some(4326),
            ),
            row: 0,
            label: None,
            properties: vec![],
            values: vec![],
            layer: 0,
        };
        let mut c = core_with(vec![poly, pt(10.0, 50.0, 1)]);
        let s = c.camera.project([10.0, 50.0]);
        assert_eq!(c.hit_at(s).map(|i| c.prepared.features[i].row), Some(1));
        let inside = c.camera.project([9.3, 49.3]);
        assert_eq!(c.hit_at(inside).map(|i| c.prepared.features[i].row), Some(0));
    }

    #[test]
    fn polygon_hole_is_not_a_hit() {
        let outer = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]];
        let hole = vec![[3.0, 3.0], [7.0, 3.0], [7.0, 7.0], [3.0, 7.0], [3.0, 3.0]];
        let f = MapFeature {
            feature: Feature::new(Geometry::Polygon(vec![outer, hole]), Some(4326)),
            row: 0,
            label: None,
            properties: vec![],
            values: vec![],
            layer: 0,
        };
        let mut c = core_with(vec![f]);
        let centre = c.camera.project([5.0, 5.0]);
        assert_eq!(c.hit_at(centre), None);
        let ring = c.camera.project([1.5, 5.0]);
        assert_eq!(c.hit_at(ring), Some(0));
    }

    #[test]
    fn zoom_target_accumulates_and_converges() {
        let mut c = core_with(vec![pt(10.0, 50.0, 0)]);
        let z0 = c.camera.level();
        c.zoom_by(1.0, [400.0, 300.0]);
        c.zoom_by(1.0, [400.0, 300.0]);
        let mut now = Instant::now();
        for _ in 0..400 {
            now += std::time::Duration::from_millis(16);
            if !c.step_anim(now) {
                break;
            }
        }
        assert!((c.camera.level() - (z0 + 2.0)).abs() < 1e-6, "{} vs {}", c.camera.level(), z0 + 2.0);
        assert!(!c.anim.active());
    }

    #[test]
    fn nudge_moves_viewport_in_that_direction() {
        let mut c = core_with(vec![pt(10.0, 50.0, 0), pt(12.0, 51.0, 1)]);
        let before = c.camera.center_world();
        c.nudge(80.0, 0.0);
        let mut now = Instant::now();
        for _ in 0..400 {
            now += std::time::Duration::from_millis(16);
            if !c.step_anim(now) {
                break;
            }
        }
        let after = c.camera.center_world();
        assert!(after[0] > before[0], "viewport should move east");
        let moved_px = (after[0] - before[0]) * c.camera.transform().scale[0];
        assert!((moved_px - 80.0).abs() < 0.5, "{moved_px}");
    }

    #[test]
    fn select_row_flies_to_the_feature() {
        let mut c = core_with(vec![pt(-100.0, 40.0, 0), pt(100.0, -30.0, 1)]);
        c.select_row(Some(1), true);
        let mut now = Instant::now();
        for _ in 0..600 {
            now += std::time::Duration::from_millis(16);
            if !c.step_anim(now) {
                break;
            }
        }
        let s = c.camera.project([100.0, -30.0]);
        assert!((s[0] - 400.0).abs() < 1.0 && (s[1] - 300.0).abs() < 1.0, "{s:?}");
        assert!(c.selected.contains(&1));
    }

    /// How many times a feature is painted: the copies from `copy_queries` that find it.
    fn painted_copies(c: &Core, id: usize, size: [f64; 2]) -> Vec<f64> {
        let t = c.camera.transform();
        let mut ids = Vec::new();
        let mut out = Vec::new();
        for (k, q) in c.copy_queries(&t, size, 24.0) {
            c.index.query_into(&q, &mut ids);
            if ids.contains(&(id as u32)) {
                out.push(k);
            }
        }
        out
    }

    #[test]
    fn across_the_dateline_each_point_is_drawn_once() {
        let mut c = core_with(vec![pt(179.99, 0., 0), pt(-179.99, 0., 1)]);
        c.camera = Camera::geo([180., 0.], 11., [800., 600.]);
        for id in 0..2 {
            assert_eq!(painted_copies(&c, id, c.camera.size()).len(), 1);
            let p = c.camera.project(if id == 0 { [179.99, 0.] } else { [-179.99, 0.] });
            assert_eq!(c.hit_at(p), Some(id));
        }
    }
    #[test]
    fn empty_map_keeps_navigation_and_measurement() {
        let mut c = core_with(vec![]);
        assert!(c.surface().is_some());
        c.toggle_projection();
        c.motion([400., 300.], [50., -80.], true);
        c.motion([200., 400.], [50., 8.], false);
        let view = c.view().unwrap();
        assert!(view.camera.pitch > 0.);
        let pos = c.pointer_coord([200., 400.]).unwrap();
        let s = c.measure_screen(pos).unwrap();
        assert!((s[0] - 200.).hypot(s[1] - 400.) < 1e-6);
        c.clear();
        assert_eq!(c.view(), Some(view));
    }

    #[test]
    fn click_jitter_and_slow_drag_use_displacement_from_press() {
        let mut drag = Drag {
            button: gpui_kit::MouseButton::Left,
            rotate: false,
            additive: false,
            box_start: None,
            last: [10., 20.],
            moved: false,
        };
        for x in [11., 9., 12., 8., 10., 11., 12.] {
            assert!(drag.advance([x, 20.]).is_none());
        }
        assert_eq!(drag.advance([13., 20.]), Some([3., 0.]));
        assert_eq!(drag.advance([12., 20.]), Some([-1., 0.]));
        assert_eq!(drag.advance([10., 20.]), Some([-2., 0.]));
        assert!(drag.moved);
    }

    #[test]
    fn dragging_continues_after_release() {
        let mut c = core_with(vec![pt(151., -33., 0)]);
        c.anim.anchor = [400., 300.];
        c.anim.momentum.begin(0);
        c.anim.momentum.record(20, 40., 0.);
        c.anim.momentum.release_pan(22, 0., 0., meridian_map::momentum::DEFAULT_INERTIA);
        let before = c.camera.center_world();
        assert!(c.step_anim(Instant::now()));
        assert!(c.camera.center_world()[0] < before[0]);
        c.anim.cancel();
        assert!(!c.step_anim(Instant::now()));
    }
    #[test]
    fn a_feature_on_the_window_edge_is_in_one_copy_not_two() {
        let window = copy_window(&Transform::linear([0.5, 0.5], [0., 0.], [1., 1.]));
        let at = |x: f64| BBox { min: [x, 0.0], max: [x, 0.0] };
        for x in [0.0, 1.0] {
            let n = (-3..=3).filter(|k| drawn_at(&at(x), f64::from(*k), window)).count();
            assert_eq!(n, 1, "x = {x}");
        }
        // A polygon spanning the seam is in both copies next to it.
        let wide = BBox { min: [0.9, 0.0], max: [1.0, 0.0] };
        let span = BBox { min: [0.0, 0.0], max: [1.0, 0.0] };
        assert!(drawn_at(&wide, 0.0, window) && !drawn_at(&wide, 1.0, window));
        assert!((-1..=1).filter(|k| drawn_at(&span, f64::from(*k), window)).count() >= 1);
    }

    #[test]
    fn planar_data_is_never_repeated() {
        let mut c = Core::new("test.pmtiles".into());
        c.set_features(
            vec![MapLayer::new("geom", vec![])],
            vec![MapFeature {
                feature: Feature::new(Geometry::Point(Some([5000.0, 4000.0])), None),
                row: 0,
                label: None,
                properties: vec![],
                values: vec![],
                layer: 0,
            }],
        );
        c.camera.set_size([800.0, 600.0]);
        let t = c.camera.transform();
        assert_eq!(c.copy_queries(&t, [800.0, 600.0], 24.0).len(), 1);
    }

    #[test]
    fn heatmap_legend_is_the_same_in_both_projections() {
        let mut c = core_with(vec![pt(10.0, 35.0, 0)]);
        let mut layer = MapLayer::new("geom", vec![]);
        layer.style = Some(crate::LayerStyle { kind: crate::LayerKind::Heatmap, ..Default::default() });
        c.set_features(vec![layer], vec![pt(10.0, 35.0, 0)]);
        assert_eq!(c.legends().len(), 1);
        c.camera = Camera::geo([0., 0.], 2., c.camera.size());
        assert_eq!(c.legends().len(), 1);
    }

    #[test]
    fn box_zoom_animates_and_flat_survives_refit() {
        let mut c = core_with(vec![]);
        c.toggle_projection();
        c.camera = c.fit_camera(false, [800., 600.]);
        let before = c.camera.level();
        assert!(!c.view().unwrap().camera.globe);
        c.box_zoom([600., 450.], [200., 150.]);
        assert_eq!(c.camera.level(), before);
        let mut now = Instant::now();
        assert!(c.step_anim(now));
        for _ in 0..300 {
            now += std::time::Duration::from_millis(16);
            if !c.step_anim(now) {
                break;
            }
        }
        assert!((c.camera.level() - before - 1.).abs() < 0.001);
        assert!(c.surface().is_none());
        c.toggle_projection();
        assert!(c.surface().is_some());
    }

    #[test]
    fn control_toggles_individual_features_even_in_one_row() {
        let mut c = core_with(vec![pt(0., 0., 0), pt(1., 0., 0)]);
        assert!(c.select_feature(0, false, [0.; 2]));
        assert!(c.select_feature(1, true, [0.; 2]));
        assert_eq!(c.selected.len(), 2);
        assert!(!c.select_feature(1, true, [0.; 2]));
        assert!(c.selected.contains(&0));
        c.select_feature(1, false, [0.; 2]);
        assert!(!c.selected.contains(&0));
        c.clear();
        assert!(c.selected.is_empty());
    }

    #[test]
    fn switching_projection_preserves_tools_styles_selection_and_location() {
        let mut c = core_with(vec![pt(151.2, -33.8, 0)]);
        c.camera = Camera::geo([151.2, -33.8], 12., [900., 600.]);
        c.measuring = true;
        c.measure.push([151.2, -33.8]);
        c.measure.push([151.3, -33.9]);
        let distance = c.measure.total();
        c.selected.insert(0);

        let style = c.style(0).clone();
        c.toggle_projection();
        assert!(c.view().unwrap().camera.flat);
        assert_eq!(c.camera.level(), 12.);
        assert!(c.measuring);
        assert_eq!(c.measure.total(), distance);
        assert_eq!(c.style(0), &style);
        assert!(c.selected.contains(&0));
        assert!((c.pointer_coord([450., 300.]).unwrap()[0] - 151.2).abs() < 1e-6);
        c.toggle_projection();
        assert!((c.camera.level() - 12.0).abs() < 1e-6);
        assert_eq!(c.measure.points.len(), 2);
    }

    #[test]
    fn globe_measurement_rejects_sky_and_keeps_hidden_endpoints_out_of_labels() {
        let mut c = core_with(vec![pt(0.0, 0.0, 0)]);
        c.camera.set_size([800.0, 600.0]);
        c.camera = Camera::geo([0., 0.], 2., c.camera.size());

        assert_eq!(c.measure_coord_at([0.0, 0.0]), None);
        assert_eq!(c.measure_coord_at([400.0, 300.0]), Some([0.0, 0.0]));
        assert_eq!(c.measure_screen([180.0, 0.0]), None);
        assert_eq!(c.measure_screen([0.0, 0.0]), Some([400.0, 300.0]));
    }

    #[test]
    fn globe_picks_visible_geometry_and_respects_layer_visibility_and_kind() {
        let mut c = core_with(vec![pt(0.0, 0.0, 0), pt(180.0, 0.0, 1)]);
        c.camera.set_size([800.0, 600.0]);
        c.camera = Camera::geo([0., 0.], 2., c.camera.size());

        assert_eq!(c.hit_at([400.0, 300.0]), Some(0));
        assert_eq!(c.hit_at([0.0, 0.0]), None);
        c.layers[0].visible = false;
        assert_eq!(c.hit_at([400.0, 300.0]), None);
        c.layers[0].visible = true;
        c.update_style(0, |s| s.kind = crate::LayerKind::Heatmap);
        assert_eq!(c.hit_at([400.0, 300.0]), None);
    }

    #[test]
    fn polar_data_is_not_moved_to_the_edge_of_the_tile_domain() {
        let mut c = core_with(vec![pt(20.0, 89.7, 0)]);
        c.camera.set_size([800.0, 600.0]);
        c.camera = Camera::geo([0., 0.], 2., c.camera.size());
        c.camera = Camera::geo([20., 85.], 2., c.camera.size());
        assert!(c.prepared.features[0].bbox.min[1] < 0.0);
        let p = c.measure_screen([20.0, 89.7]).unwrap();
        assert_eq!(c.hit_at(p), Some(0));
        assert!(
            c.copy_queries(&c.view_transform(), c.camera.size(), 0.0)
                .iter()
                .any(|(_, b)| b.intersects(&c.prepared.features[0].bbox))
        );
    }

    #[test]
    fn installing_unknown_coordinates_exits_globe_without_fake_lon_lat() {
        let mut c = core_with(vec![pt(10.0, 35.0, 0)]);
        c.camera = Camera::geo([0., 0.], 2., c.camera.size());
        let mut xy = pt(5100.0, 6480.0, 0);
        xy.feature.srid = None;
        c.set_features(vec![MapLayer::new("geom", vec![])], vec![xy]);
        assert_eq!(c.prepared.mode, Mode::Planar);
        assert!(!c.surface().is_some());
    }

    #[test]
    fn grid_lines_planar_include_axis() {
        let cam = Camera::Planar(theta_geo::PlanarView {
            center: [0.0, 0.0],
            units_per_px: 1.0,
            size: [600.0, 400.0],
        });
        let g = grid_spec(&cam);
        assert!(g.vertical.iter().any(|l| l.axis));
        assert!(g.vertical.len() >= 4 && g.horizontal.len() >= 3);
    }
}
