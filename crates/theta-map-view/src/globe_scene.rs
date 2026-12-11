//! Native globe painter: offline land, horizon-clipped data and batched GPUI meshes.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use gpui_kit::{
    BorderStyle, Bounds, ContentMask, Corners, Hsla, Path, Pixels, Point, Rgba, Window, point, px, quad, size,
};

use crate::core::Core;
use crate::globe::{
    AltitudeScale, Elevation, GlobeCamera, GlobeData, GlobeGeometry, Screen, V3, direction, horizon,
    prism_faces, visible_segment,
};
use crate::globe_pick::{Hit, HitIndex};
use crate::model::{GeometryHeight, MapLayer};
use crate::scene::{Colors, Meshes, SlotInfo};

const POINT_LIMIT: usize = 6_000;
const SEGMENT_LIMIT: usize = 28_000;
const SHADE_COUNT: usize = 12;
const MIN_CELL: f32 = 6.0;
const SELECTED_POINT_LIMIT: usize = 512;
const PICK_RADIUS: f32 = 7.0;

#[derive(Default)]
pub(crate) struct Globe {
    pub(crate) active: bool,
    pub(crate) camera: GlobeCamera,
    pub(crate) data: Arc<GlobeData>,
    pub(crate) elevation: Vec<Elevation>,
    max: Vec<f64>,
    saved_elevation: HashMap<String, SavedElevation>,
    hits: HitIndex,
    hit_key: Option<HitKey>,
    backdrop: Option<Backdrop>,
    pub(crate) thinned: bool,
}

enum SavedColumn {
    /// Synthetic labels are only presentation: a newly colliding SQL column can shift their suffix.
    Geometry(GeometryHeight),
    Result(String),
}

impl SavedColumn {
    fn from_column(layer: &MapLayer, column: usize) -> Option<Self> {
        let name = layer.columns.get(column)?;
        Some(layer.geometry_height(column).map_or_else(|| Self::Result(name.clone()), Self::Geometry))
    }

    fn resolve(&self, layer: &MapLayer) -> Option<usize> {
        let mut matches = layer.columns.iter().enumerate().filter_map(|(i, name)| {
            let provenance = layer.geometry_height(i);
            match self {
                Self::Geometry(kind) => (provenance == Some(*kind)).then_some(i),
                Self::Result(saved) => (provenance.is_none() && saved == name).then_some(i),
            }
        });
        // An unaliased duplicate name cannot identify the original result field on reload.
        let i = matches.next()?;
        matches.next().is_none().then_some(i)
    }
}

enum SavedElevation {
    Surface,
    Altitude(SavedColumn, AltitudeScale),
    Bars(SavedColumn),
}
impl SavedElevation {
    fn resolve(&self, layer: &MapLayer) -> Option<Elevation> {
        match self {
            Self::Surface => Some(Elevation::Surface),
            Self::Altitude(column, scale) => {
                let i = column.resolve(layer)?;
                layer.permits_metric_height(i).then_some(Elevation::Altitude(i, *scale))
            }
            Self::Bars(column) => column.resolve(layer).map(Elevation::Bars),
        }
    }
}

impl Globe {
    pub(crate) fn install(
        &mut self,
        data: Arc<GlobeData>,
        can_globe: bool,
        layers: &[crate::MapLayer],
        source: &[crate::MapFeature],
    ) {
        self.active &= can_globe;
        self.data = data;
        self.elevation = vec![Elevation::Surface; layers.len()];
        self.max = vec![0.0; layers.len()];
        self.hit_key = None;
        self.thinned = self.data.omitted > 0;
        for (i, layer) in layers.iter().enumerate() {
            if let Some(mode) = self.saved_elevation.get(&layer.name).and_then(|choice| choice.resolve(layer))
            {
                // Keep the remembered column if this page has only nulls, without drawing a false altitude.
                self.apply_elevation(i, mode, source);
                continue;
            }
            if let Some(j) = SavedColumn::Geometry(GeometryHeight::EllipsoidalMetres).resolve(layer) {
                self.apply_elevation(i, Elevation::Altitude(j, AltitudeScale::Overview), source);
            }
        }
    }

    pub(crate) fn set_elevation(
        &mut self,
        id: usize,
        layer: &MapLayer,
        mode: Elevation,
        source: &[crate::MapFeature],
    ) {
        let choice = match mode {
            Elevation::Surface => SavedElevation::Surface,
            Elevation::Altitude(col, scale) if layer.permits_metric_height(col) => {
                let Some(key) = SavedColumn::from_column(layer, col) else { return };
                SavedElevation::Altitude(key, scale)
            }
            Elevation::Altitude(_, _) => return,
            Elevation::Bars(col) => {
                let Some(key) = SavedColumn::from_column(layer, col) else { return };
                SavedElevation::Bars(key)
            }
        };
        if self.apply_elevation(id, mode, source) {
            self.saved_elevation.insert(layer.name.clone(), choice);
        }
    }

    fn apply_elevation(&mut self, layer: usize, mode: Elevation, source: &[crate::MapFeature]) -> bool {
        let Some(slot) = self.elevation.get_mut(layer) else { return false };
        self.max[layer] = if let Some(i) = mode.column() {
            let Some(max) = source
                .iter()
                .filter(|f| f.layer == layer)
                .filter_map(|f| f.values.get(i).and_then(|v| v.num()))
                .reduce(f64::max)
            else {
                return false;
            };
            max.max(0.0)
        } else {
            0.0
        };
        *slot = mode;
        self.hit_key = None;
        true
    }

    pub(crate) fn reserve_height_room(&mut self, layers: &[crate::MapLayer]) {
        let largest = self
            .elevation
            .iter()
            .zip(&self.max)
            .zip(layers)
            .filter(|(_, layer)| layer.visible)
            .map(|((mode, &positive_max), _)| mode.radius(Some(positive_max), positive_max))
            .fold(1.0, f32::max);
        self.camera.set_height_headroom(largest);
    }

    pub(crate) fn hit_at(&self, p: [f64; 2]) -> Option<usize> {
        if self.hit_key.as_ref().is_some_and(|key| key.view.camera == self.camera) {
            self.hits.pick(p.map(|n| n as f32))
        } else {
            None
        }
    }
}

struct HitKey {
    view: View,
    selected: Option<usize>,
    visible: Vec<bool>,
    styles: Vec<u64>,
}

impl HitKey {
    fn current(&self, core: &Core, view: View) -> bool {
        self.view == view
            && self.selected == core.selected_row
            && self.styles == core.ls.style_version
            && self.visible.iter().copied().eq(core.layers.iter().map(|layer| layer.visible))
    }
}

struct Land {
    verts: Vec<V3>,
    triangles: Vec<[usize; 3]>,
}

static LAND: LazyLock<Land> = LazyLock::new(|| {
    let bytes = include_bytes!("../assets/land-110m.bin");
    let n = u32::from_le_bytes(bytes[..4].try_into().expect("mesh header")) as usize;
    let start = 4 + 4 * n;
    let verts = bytes[4..start]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| {
            direction([
                f64::from(i16::from_le_bytes([b[0], b[1]])) / 100.0,
                f64::from(i16::from_le_bytes([b[2], b[3]])) / 100.0,
            ])
        })
        .collect();
    let triangles = bytes[start..]
        .as_chunks::<6>()
        .0
        .iter()
        .map(|b| std::array::from_fn(|i| usize::from(u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]))))
        .collect();
    Land { verts, triangles }
});

static GRID: LazyLock<Vec<Vec<V3>>> = LazyLock::new(|| {
    let parallels = (-60..=60)
        .step_by(30)
        .map(|y| (-180..=180).step_by(4).map(|x| direction([f64::from(x), f64::from(y)])).collect());
    let meridians = (-180..180)
        .step_by(30)
        .map(|x| (-90..=90).step_by(3).map(|y| direction([f64::from(x), f64::from(y)])).collect());
    parallels.chain(meridians).collect()
});

#[derive(Copy, Clone, PartialEq)]
struct View {
    camera: GlobeCamera,
    size: Screen,
    origin: Point<Pixels>,
    radius: f32,
}

impl View {
    fn center(self) -> Screen {
        self.size.map(|n| n * 0.5)
    }

    fn xy(self, v: V3, raised: f32) -> Screen {
        let c = self.center();
        [c[0] + v[0] * self.radius * raised, c[1] + v[1] * self.radius * raised]
    }

    fn pt(self, p: Screen) -> Point<Pixels> {
        point(self.origin.x + px(p[0]), self.origin.y + px(p[1]))
    }

    fn code(self, p: Screen) -> u8 {
        outcode_bounds(p, [-12.0; 2], self.size.map(|n| n + 12.0))
    }

    fn ring(self, at: Screen, r: f32, fill: Hsla, stroke: Hsla, sw: f32, window: &mut Window) {
        let p = self.pt([at[0] - r, at[1] - r]);
        let b = Bounds { origin: p, size: size(px(r * 2.0), px(r * 2.0)) };
        window.paint_quad(quad(b, Corners::all(px(r)), fill, px(sw), stroke, BorderStyle::default()));
    }
}

fn outcode_bounds(p: Screen, lo: Screen, hi: Screen) -> u8 {
    u8::from(p[0] < lo[0])
        | (u8::from(p[0] > hi[0]) << 1)
        | (u8::from(p[1] < lo[1]) << 2)
        | (u8::from(p[1] > hi[1]) << 3)
}

struct Backdrop {
    view: View,
    land: [Option<Path<Pixels>>; SHADE_COUNT],
    grid: Option<Path<Pixels>>,
}

fn triangle(path: &mut Option<Path<Pixels>>, [a, b, c]: [Point<Pixels>; 3]) {
    let st = point(0.0, 1.0);
    path.get_or_insert_with(|| Path::new(a)).push_triangle((a, b, c), (st, st, st));
}

fn strip(a: Screen, b: Screen, width: f32) -> Option<[Screen; 4]> {
    let v = [b[0] - a[0], b[1] - a[1]];
    let span = v[0].hypot(v[1]);
    if span <= 0.06 {
        return None;
    }
    let d = [-v[1] * width * 0.5 / span, v[0] * width * 0.5 / span];
    Some([
        [a[0] + d[0], a[1] + d[1]],
        [b[0] + d[0], b[1] + d[1]],
        [b[0] - d[0], b[1] - d[1]],
        [a[0] - d[0], a[1] - d[1]],
    ])
}

impl Backdrop {
    fn new(view: View) -> Self {
        let land_proj: Vec<_> = LAND.verts.iter().map(|&v| view.camera.project(v)).collect();
        let mut land = std::array::from_fn(|_| None);
        for &indices in &LAND.triangles {
            let v = indices.map(|i| land_proj[i]);
            if v.iter().all(|p| p[2] < 0.0) {
                continue;
            }
            // One clipping plane against a triangle yields at most four vertices.
            let mut clipped = [[0.0; 3]; 4];
            let mut n = 0;
            for i in 0..3 {
                let (a, b) = (v[i], v[(i + 1) % 3]);
                if a[2] >= 0.0 {
                    clipped[n] = a;
                    n += 1;
                }
                if (a[2] >= 0.0) != (b[2] >= 0.0) {
                    clipped[n] = horizon(a, b);
                    n += 1;
                }
            }
            let screen = clipped.map(|p| view.xy(p, 1.0));
            if n < 3 || screen[..n].iter().fold(u8::MAX, |c, &p| c & view.code(p)) != 0 {
                continue;
            }
            let visible = &clipped[..n];
            let light =
                visible.iter().map(|v| -0.38 * v[0] - 0.42 * v[1] + 0.82 * v[2]).sum::<f32>() / n as f32;
            let shade = (((light + 0.72) / 1.72).clamp(0.0, 1.0) * (SHADE_COUNT - 1) as f32).round() as usize;
            for i in 1..n - 1 {
                triangle(&mut land[shade], [screen[0], screen[i], screen[i + 1]].map(|p| view.pt(p)));
            }
        }
        let mut grid = None;
        for line in GRID.iter() {
            for seg in line.windows(2) {
                let Some((a, b)) = visible_segment(view.camera.project(seg[0]), view.camera.project(seg[1]))
                else {
                    continue;
                };
                let (a, b) = (view.xy(a, 1.0), view.xy(b, 1.0));
                if view.code(a) & view.code(b) != 0 {
                    continue;
                }
                if let Some(quad) = strip(a, b, 0.75) {
                    let [a, b, c, d] = quad.map(|p| view.pt(p));
                    triangle(&mut grid, [a, b, c]);
                    triangle(&mut grid, [a, c, d]);
                }
            }
        }
        Self { view, land, grid }
    }

    fn paint(&self, colors: &Colors, window: &mut Window) {
        let v = self.view;
        let mid = v.center();
        let r = v.radius;
        let rgb = |r, g, b| Hsla::from(Rgba { r, g, b, a: 1.0 });
        let (ocean_deep, ocean_light, land_dark, land_light, edge) = if colors.dark {
            (
                rgb(0.045, 0.10, 0.16),
                rgb(0.11, 0.25, 0.34),
                rgb(0.15, 0.24, 0.30),
                rgb(0.31, 0.46, 0.45),
                rgb(0.36, 0.63, 0.76),
            )
        } else {
            (
                rgb(0.59, 0.71, 0.78),
                rgb(0.87, 0.93, 0.96),
                rgb(0.38, 0.54, 0.52),
                rgb(0.65, 0.77, 0.67),
                rgb(0.30, 0.48, 0.64),
            )
        };
        let transparent = colors.bg.opacity(0.0);
        v.ring(mid, r + 9.0, transparent, edge.opacity(0.06), 4.0, window);
        v.ring(mid, r + 5.0, transparent, edge.opacity(0.11), 2.5, window);
        v.ring(mid, r + 1.5, ocean_deep, edge.opacity(0.50), 1.5, window);
        // Inscribed shells give the sphere volume with a handful of GPU quads. Each
        // shell is offset less than its inset, never bleeding over the limb.
        for i in 1..=14 {
            let u = i as f32 / 15.0;
            let radius = r * (1.0 - u * 0.54);
            let c = [mid[0] - r * u * 0.25, mid[1] - r * u * 0.26];
            v.ring(c, radius, ocean_deep.blend(ocean_light.opacity(u * 0.94)), transparent, 0.0, window);
        }
        for (i, path) in self.land.iter().enumerate() {
            if let Some(path) = path {
                let shade = (i as f32 / (SHADE_COUNT - 1) as f32).powf(0.85);
                let color = land_dark.blend(land_light.opacity(shade));
                window.paint_path(path.clone(), color);
            }
        }
        if let Some(grid) = &self.grid {
            window.paint_path(grid.clone(), edge.opacity(if colors.dark { 0.17 } else { 0.21 }));
        }
    }
}

fn draw_diamond(
    meshes: &mut Meshes,
    view: View,
    s: usize,
    p: Screen,
    r: f32,
    color: Hsla,
    window: &mut Window,
) {
    let corners =
        [[p[0], p[1] - r], [p[0] + r, p[1]], [p[0], p[1] + r], [p[0] - r, p[1]]].map(|p| view.pt(p));
    let mesh = meshes.slot(s);
    mesh.triangle(corners[0], corners[1], corners[2], color, window);
    mesh.triangle(corners[0], corners[2], corners[3], color, window);
}

fn paint_data(core: &mut Core, view: View, colors: &Colors, window: &mut Window) {
    let slots = SlotInfo::new(core);
    // Paint all structural strokes first; their hit targets likewise sit under marks.
    let mut lines = Meshes::new(core.ls.n_slots);
    let mut stems = Meshes::new(core.ls.n_slots);
    let mut bright_sides = Meshes::new(core.ls.n_slots);
    let mut dots = Meshes::new(core.ls.n_slots);
    let mut highlighted = Vec::new();
    let mut points = 0usize;
    let mut selected_points = 0usize;
    let mut segments = 0usize;
    let rebuild_hit = core.globe.hit_key.as_ref().is_none_or(|key| !key.current(core, view));
    let mut hit = std::mem::take(&mut core.globe.hits);
    if rebuild_hit {
        hit.reset(view.size);
    }
    // Allocate the budget across the viewport rather than always taking the first
    // packed prefix of a geography-sorted query. Zoom naturally reveals finer detail.
    let cell_width = ((view.size[0] * view.size[1]) / (POINT_LIMIT as f32 * 0.94)).sqrt().max(MIN_CELL);
    let (nx, ny) = ((view.size[0] / cell_width).ceil() as usize, (view.size[1] / cell_width).ceil() as usize);
    let dense = core.prepared.features.len() > POINT_LIMIT;
    let cell_cap = nx.saturating_mul(ny).min(4_000_000);
    let mut cells = if dense { vec![false; cell_cap] } else { Vec::new() };
    let mut thinned = core.globe.data.omitted > 0;
    // Draw normal rows, then emphasize selected rows separately; a selected row is
    // never hidden merely because its screen cell or the scene budget is already full.
    for (id, g) in core.globe.data.geometry.iter().enumerate() {
        let f = &core.prepared.features[id];
        if !core.layer_visible(f) {
            continue;
        }
        let selected = core.selected_row == Some(f.row);
        let active = selected || core.hover == Some(id);
        // Most rows in a scatterplot are points. Cull the far hemisphere before
        // touching row values, layer styles, colours or hit structures.
        let projected_point = if let GlobeGeometry::Point(v) = g {
            let v = view.camera.project(*v);
            if v[2] < 0.0 || view.code(view.xy(v, 0.88)) & view.code(view.xy(v, 1.32)) != 0 {
                continue;
            }
            Some(v)
        } else {
            None
        };
        let slot = core.slot(id);
        let opacity = slots.opacity_slot(core, slot);
        if opacity <= 0.001 {
            continue;
        }
        let color = slots.color(slot);
        let fill = color.opacity(opacity);
        let stem = color.blend(colors.bg.opacity(0.32)).opacity(opacity);
        let mode = core.globe.elevation.get(f.layer).unwrap_or(&Elevation::Surface);
        let raised = mode.radius(
            mode.column().and_then(|i| core.source[f.src].values.get(i)).and_then(|v| v.num()),
            core.globe.max.get(f.layer).copied().unwrap_or_default(),
        );
        let mut add_point = |v: V3| {
            if v[2] < 0.0 {
                return;
            }
            let base = view.xy(v, 1.0);
            let cap = view.xy(v, raised);
            if view.code(base) & view.code(cap) != 0 {
                return;
            }
            if selected {
                if selected_points >= SELECTED_POINT_LIMIT {
                    thinned = true;
                    return;
                }
                selected_points += 1;
            } else {
                let cell = if dense && view.code(cap) == 0 {
                    let ix = (cap[0] / cell_width).floor() as usize;
                    let iy = (cap[1] / cell_width).floor() as usize;
                    (ix < nx && iy < ny).then(|| iy * nx + ix)
                } else {
                    None
                };
                if points >= POINT_LIMIT || cell.and_then(|i| cells.get(i)).copied().unwrap_or(false) {
                    thinned = true;
                    return;
                }
                if let Some(used) = cell.and_then(|i| cells.get_mut(i)) {
                    *used = true;
                }
            }
            let r = core.ls.radius_of.get(id).copied().unwrap_or(4.0).clamp(2.5, 15.0);
            if matches!(mode, Elevation::Bars(_)) && raised > 1.0 {
                let faces = prism_faces(v, raised, (r * 0.70).max(2.0) / view.radius);
                for (side, face) in faces.into_iter().enumerate() {
                    let Some(corners) = face else { continue };
                    let (mesh, color) = if side == 4 {
                        (dots.slot(slot), fill)
                    } else if side % 2 == 0 {
                        (bright_sides.slot(slot), color.blend(colors.fg.opacity(0.12)).opacity(opacity))
                    } else {
                        (stems.slot(slot), stem)
                    };
                    let [a, b, c, d] = corners.map(|p| view.pt(view.xy(p, 1.0)));
                    mesh.triangle(a, b, c, color, window);
                    mesh.triangle(a, c, d, color, window);
                }
            } else {
                if let Some(q) = strip(base, cap, 2.0) {
                    let [a, b, c, d] = q.map(|p| view.pt(p));
                    let m = stems.slot(slot);
                    m.triangle(a, b, c, stem, window);
                    m.triangle(a, c, d, stem, window);
                }
                draw_diamond(&mut dots, view, slot, cap, r, fill, window);
            }
            if active && highlighted.len() < 500 {
                highlighted.push((cap, r));
            }
            if rebuild_hit {
                hit.add(
                    Hit {
                        a: base,
                        b: cap,
                        feature: id,
                        reach: r.max(PICK_RADIUS),
                        depth: v[2] * raised,
                        marker: true,
                    },
                    view.size,
                );
            }
            points += 1;
        };
        match g {
            GlobeGeometry::Empty => {}
            GlobeGeometry::Point(_) => {
                if let Some(v) = projected_point {
                    add_point(v);
                }
            }
            GlobeGeometry::Parts(parts) => {
                parts.points.iter().map(|v| view.camera.project(*v)).for_each(&mut add_point);
                let width = core.style(f.layer).stroke_width.clamp(1.0, 10.0);
                for polyline in &parts.lines {
                    if segments >= SEGMENT_LIMIT {
                        thinned = true;
                        break;
                    }
                    let mut prev = view.camera.project(polyline[0]);
                    for &v in &polyline[1..] {
                        let next = view.camera.project(v);
                        let clipped = visible_segment(prev, next);
                        prev = next;
                        let Some((a, b)) = clipped else {
                            continue;
                        };
                        let depth = (a[2] + b[2]) * 0.5 * raised;
                        let (a, b) = (view.xy(a, raised), view.xy(b, raised));
                        if view.code(a) & view.code(b) != 0 {
                            continue;
                        }
                        if let Some(q) = strip(a, b, if active { width + 1.5 } else { width }) {
                            let [pa, pb, pc, pd] = q.map(|p| view.pt(p));
                            let m = lines.slot(slot);
                            m.triangle(pa, pb, pc, fill, window);
                            m.triangle(pa, pc, pd, fill, window);
                            if rebuild_hit {
                                hit.add(
                                    Hit {
                                        a,
                                        b,
                                        feature: id,
                                        reach: width.max(PICK_RADIUS),
                                        depth,
                                        marker: false,
                                    },
                                    view.size,
                                );
                            }
                            segments += 1;
                            if segments >= SEGMENT_LIMIT {
                                thinned = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    let fill = |i| slots.color(i).opacity(slots.opacity_slot(core, i));
    lines.flush(fill, window);
    let shade = |i, color: Hsla, amount| {
        slots.color(i).blend(color.opacity(amount)).opacity(slots.opacity_slot(core, i))
    };
    stems.flush(|i| shade(i, colors.bg, 0.32), window);
    bright_sides.flush(|i| shade(i, colors.fg, 0.12), window);
    dots.flush(fill, window);
    for (p, r) in highlighted {
        view.ring(p, r + 3.5, colors.bg.opacity(0.0), colors.accent, 1.5, window);
    }
    core.globe.hits = hit;
    if rebuild_hit {
        core.globe.hit_key = Some(HitKey {
            view,
            selected: core.selected_row,
            visible: core.layers.iter().map(|layer| layer.visible).collect(),
            styles: core.ls.style_version.clone(),
        });
    }
    core.globe.thinned = thinned;
}

pub(crate) fn paint_globe(core: &mut Core, bounds: Bounds<Pixels>, colors: &Colors, window: &mut Window) {
    let sz = [f64::from(bounds.size.width), f64::from(bounds.size.height)];
    let view = View {
        camera: core.globe.camera,
        size: sz.map(|p| p as f32),
        origin: bounds.origin,
        radius: core.globe.camera.radius(sz),
    };
    core.grid_shown = false;
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        if core.globe.backdrop.as_ref().is_none_or(|b| b.view != view) {
            core.globe.backdrop = Some(Backdrop::new(view));
        }
        if let Some(backdrop) = &core.globe.backdrop {
            backdrop.paint(colors, window);
        }
        paint_data(core, view, colors, window);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_selected_height_by_column_name_and_does_not_infer_text_altitude() {
        use crate::{MapFeature, MapLayer, MapValue};
        use theta_geo::{Feature, Geometry};
        let original = MapLayer::new("stations", vec!["altitude_m".into(), "samples".into()]);
        let source = [MapFeature {
            feature: Feature::new(Geometry::Point(Some([151.7, -32.9])), Some(4326)),
            layer: 0,
            row: 0,
            label: None,
            properties: vec![],
            values: vec![MapValue::Text("missing".into()), MapValue::Num(320.0)],
        }];
        let mut globe = Globe::default();
        globe.install(Arc::default(), true, std::slice::from_ref(&original), &source);
        assert_eq!(globe.elevation[0], Elevation::Surface);
        globe.set_elevation(0, &original, Elevation::Bars(1), &source);
        assert_eq!(globe.max[0], 320.0);
        let swapped = MapLayer::new("stations", vec!["samples".into(), "altitude_m".into()]);
        let mut source = source;
        source[0].values.swap(0, 1);
        globe.install(Arc::default(), true, &[swapped], &source);
        assert_eq!(globe.elevation[0], Elevation::Bars(0));
        assert_eq!(globe.max[0], 320.0);
    }

    #[test]
    fn synthetic_height_selection_survives_alias_collisions_and_raw_z_never_becomes_metres() {
        use crate::{MapFeature, MapValue};
        use theta_geo::{Feature, Geometry};
        let f = |row, values| MapFeature {
            feature: Feature::new(Geometry::Point(Some([151.7, -32.9])), Some(7843)),
            layer: 0,
            row,
            label: None,
            properties: vec![],
            values,
        };
        let mut original = MapLayer::new(
            "stations",
            vec!["Geometry altitude (m)".into(), "Geometry Z (source units)".into(), "sample_count".into()],
        );
        original.push_geometry_height("Geometry altitude (m) (2)".into(), GeometryHeight::EllipsoidalMetres);
        original.push_geometry_height("Geometry Z (source units) (2)".into(), GeometryHeight::RawZ);
        let num = MapValue::Num;
        let nil = MapValue::Null;
        let source = [
            f(0, vec![num(900.0), num(900.0), num(82.0), num(42.0), nil.clone()]),
            f(1, vec![num(900.0), num(900.0), num(5.0), num(-12.0), nil.clone()]),
            f(2, vec![num(900.0), num(900.0), num(3.0), nil.clone(), num(7.0)]),
        ];
        let mut globe = Globe::default();
        globe.install(Arc::default(), true, std::slice::from_ref(&original), &source);
        assert_eq!(globe.elevation[0], Elevation::Altitude(3, AltitudeScale::Overview));
        assert_eq!(globe.max[0], 42.0);
        for scale in [AltitudeScale::Overview, AltitudeScale::Actual] {
            globe.set_elevation(0, &original, Elevation::Altitude(4, scale), &source);
            assert_eq!(globe.elevation[0], Elevation::Altitude(3, AltitudeScale::Overview));
            assert!(!globe.saved_elevation.contains_key("stations"));
            assert!(
                SavedElevation::Altitude(SavedColumn::Geometry(GeometryHeight::RawZ), scale)
                    .resolve(&original)
                    .is_none()
            );
        }
        globe.set_elevation(0, &original, Elevation::Altitude(3, AltitudeScale::Actual), &source);
        let mut no_collision = MapLayer::new("stations", vec!["sample_count".into()]);
        no_collision.push_geometry_height("Geometry altitude (m)".into(), GeometryHeight::EllipsoidalMetres);
        let single = [f(0, vec![num(82.0), num(42.0)])];
        globe.install(Arc::default(), true, &[no_collision], &single);
        assert_eq!(globe.elevation[0], Elevation::Altitude(1, AltitudeScale::Actual));
        globe.install(Arc::default(), true, std::slice::from_ref(&original), &source);
        assert_eq!(globe.elevation[0], Elevation::Altitude(3, AltitudeScale::Actual));
        globe.set_elevation(0, &original, Elevation::Altitude(2, AltitudeScale::Actual), &source);
        assert_eq!(globe.elevation[0], Elevation::Altitude(2, AltitudeScale::Actual));
        globe.set_elevation(0, &original, Elevation::Bars(4), &source);
        assert_eq!(globe.elevation[0], Elevation::Bars(4));
        assert_eq!(globe.max[0], 7.0);

        let mut reload = MapLayer::new("stations", vec!["sample_count".into()]);
        reload.push_geometry_height("Geometry altitude (m)".into(), GeometryHeight::EllipsoidalMetres);
        reload.push_geometry_height("Geometry Z (source units)".into(), GeometryHeight::RawZ);
        let sparse = [f(0, vec![num(8.0), num(42.0), nil.clone()])];
        globe.install(Arc::default(), true, std::slice::from_ref(&reload), &sparse);
        assert_eq!(globe.elevation[0], Elevation::Surface);
        let revised = [f(0, vec![num(8.0), nil, num(9.0)])];
        globe.install(Arc::default(), true, std::slice::from_ref(&reload), &revised);
        assert_eq!(globe.elevation[0], Elevation::Bars(2));
        assert_eq!(globe.max[0], 9.0);

        let mut raw_only = MapLayer::new("stations", vec!["Geometry altitude (m)".into()]);
        raw_only.push_geometry_height("Geometry Z (source units)".into(), GeometryHeight::RawZ);
        let mut clean = Globe::default();
        clean.install(Arc::default(), true, &[raw_only], &[f(0, vec![num(200.0), num(7.0)])]);
        assert_eq!(clean.elevation[0], Elevation::Surface);

        let literal = MapLayer::new("stations", vec!["altitude_m".into()]);
        globe.install(Arc::default(), true, &[literal], &[f(0, vec![num(200.0)])]);
        assert_eq!(globe.elevation[0], Elevation::Surface);
        let stale = SavedElevation::Altitude(
            SavedColumn::Result("Geometry Z (source units)".into()),
            AltitudeScale::Actual,
        );
        assert!(
            stale.resolve(&reload).is_none(),
            "a previously ordinary field can never resolve to synthetic raw Z"
        );
    }

    #[test]
    fn baked_land_mesh_is_bounded_and_uses_valid_indices() {
        assert!((7000..10000).contains(&LAND.verts.len()));
        assert!(LAND.triangles.iter().flatten().all(|i| *i < LAND.verts.len()));
        assert!(LAND.verts.iter().all(|v| (crate::globe::dot(*v, *v) - 1.0).abs() < 1e-5));
    }
}
