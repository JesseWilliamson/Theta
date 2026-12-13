//! Painting of arcs and the shared layer-label overlay.
//!
//! Both honour the layer's tiling budget (`arc::budget`): more arcs or labels than the budget
//! in view are thinned evenly, unless "Keep every feature" is on.

use crate::agg::{AggOutput, cluster_radius};
use crate::arc::{self, ArcItem};
use crate::core::Core;
use crate::labels::{self, Candidate};
use crate::scene::{Cx, MARGIN, SlotInfo, circle, line_pieces, paint_text, stroke_path};
use crate::style::LayerKind;
use crate::tiler::{ArcTiles, TileSpace};
use crate::world::Mode;
use gpui_kit::{App, BorderStyle, Bounds, Corners, Window, hsla, px, quad, size};
use std::sync::Arc;

/// Endpoints of the arcs of `layer` (see `arc::endpoints`).
pub fn build_arcs(core: &Core, layer: usize) -> Vec<ArcItem> {
    let dest =
        core.style(layer).arcs.dest.as_ref().and_then(|n| core.layers.iter().position(|l| &l.name == n));
    arc::endpoints(&core.prepared, layer, dest, core.prepared.mode == Mode::Geographic)
}

/// The arcs of `layer`, built once per style version.
fn arcs_of(core: &mut Core, layer: usize) -> Arc<ArcTiles> {
    let ver = core.ls.style_version.get(layer).copied().unwrap_or(0);
    if let Some((v, a)) = core.ls.arcs.get(&layer)
        && *v == ver
    {
        return a.clone();
    }
    let space = core.ls.tile_source.as_ref().map_or_else(TileSpace::geographic, |s| s.space);
    let a = Arc::new(ArcTiles::new(build_arcs(core, layer), space));
    core.ls.arcs.insert(layer, (ver, a.clone()));
    a
}

/// Use the same subset of arcs for the paths and their text.
fn visible_arcs(
    core: &Core,
    layer: usize,
    items: &ArcTiles,
    cx: &Cx,
    sz: [f64; 2],
) -> (Vec<(f64, usize)>, usize) {
    let tiling = &core.style(layer).tiling;
    let limit = arc::budget(tiling.point_budget, tiling.keep_every_feature);
    let mut seen = Vec::new();
    for (k, rect) in core.copy_queries(&cx.t, sz, MARGIN) {
        seen.extend(items.query(rect).into_iter().map(|i| (k, i)));
    }
    (arc::thin(&seen, limit), seen.len())
}

/// Draw the Arcs layers.
pub fn paint_arcs(core: &mut Core, cx: &Cx, sz: [f64; 2], window: &mut Window) {
    core.ls.thinned.clear();
    let geographic = core.prepared.mode == Mode::Geographic;
    for layer in 0..core.layers.len() {
        if !core.layers[layer].visible || core.kind(layer) != LayerKind::Arcs {
            continue;
        }
        let st = core.style(layer).clone();
        let items = arcs_of(core, layer);
        let (shown, wanted) = visible_arcs(core, layer, &items, cx, sz);
        core.ls.thinned.insert(layer, (shown.len(), wanted));
        let info = SlotInfo::new(core);
        let rim = hsla(0.0, 0.0, 1.0, 0.9);
        for (k, i) in shown {
            let a = &items.items[i];
            let id = a.id as usize;
            let slot = core.slot(id);
            let color = info.color(slot).opacity(0.85 * st.opacity);
            let width = core.ls.width_of.get(id).copied().unwrap_or(1.5);
            let path = arc::world_path(geographic, a.o, a.d, None);
            for pts in line_pieces(cx, k, &path, &mut Vec::new()) {
                stroke_path(cx, &pts, false, width, color, window);
            }
            for c in path.first().into_iter().chain(path.last()) {
                if let Some(p) = cx.project([c[0] + k, c[1]]) {
                    circle(cx, p, 2.5 + width / 2.0, color, 1.0, rim, window);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Anchor {
    area: f64,
    id: usize,
    screen: [f64; 2],
    marker: bool,
}

/// Place text on rendered arc midpoints, on single markers after clustering, or
/// on source features for density layers where many rows share one cell.
fn anchors(
    core: &mut Core,
    layer: usize,
    cx: &Cx,
    sz: [f64; 2],
    reserved: &mut Vec<Candidate>,
) -> Vec<Anchor> {
    let kind = core.kind(layer);
    let mut out = Vec::new();
    let visible = |p: &[f64; 2]| p[0] >= 0. && p[0] < sz[0] && p[1] >= 0. && p[1] < sz[1];
    if kind == LayerKind::Arcs {
        let geographic = core.prepared.mode == Mode::Geographic;
        let items = arcs_of(core, layer);
        for (k, i) in visible_arcs(core, layer, &items, cx, sz).0 {
            let a = &items.items[i];
            let path = arc::world_path(geographic, a.o, a.d, Some(2));
            let c = path[path.len() / 2];
            if let Some(screen) = cx.project([c[0] + k, c[1]]).filter(visible) {
                out.push(Anchor { area: 0., id: a.id as usize, screen, marker: false });
            }
        }
    } else if kind == LayerKind::Clusters {
        let Some(state) = core.ls.agg.get(&layer) else { return out };
        let AggOutput::Clusters(clusters) = &state.out else { return out };
        for c in clusters.tiles.visible(&clusters.groups, cx.t, sz, 44., cx.surface.is_some()) {
            let Some(screen) = cx.project(cx.t.nearest(c.xy)).filter(visible) else { continue };
            if c.count == 1 {
                out.push(Anchor { area: 0., id: c.feature as usize, screen, marker: true });
            } else {
                let r = f64::from(cluster_radius(c.count));
                reserved.push(Candidate { id: 0, x: screen[0] - r, y: screen[1] - r, w: r * 2., h: r * 2. });
            }
        }
    } else {
        let mut ids = Vec::new();
        if core.is_tiled(layer) {
            for (l, tile) in &core.ls.drawn {
                if *l == layer {
                    ids.extend_from_slice(&tile.ids);
                }
            }
            ids.sort_unstable();
            ids.dedup();
        }
        for (k, rect) in core.copy_queries(&cx.t, sz, MARGIN) {
            if !core.is_tiled(layer) {
                // Density overlays label original features, before aggregation.
                core.index.query_into(&rect, &mut ids);
            }
            for &i in &ids {
                let id = i as usize;
                let f = &core.prepared.features[id];
                if f.layer != layer || (kind == LayerKind::Lines && !f.kinds.lines) {
                    continue;
                }
                let c = f.bbox.center();
                if c[0] < rect.min[0] || c[0] >= rect.max[0] {
                    continue;
                }
                if let Some(screen) = cx.project([c[0] + k, c[1]]).filter(visible) {
                    let area = f.bbox.width() * f.bbox.height();
                    let marker = kind == LayerKind::Points
                        || (kind == LayerKind::Auto && f.kinds.points && !f.kinds.polygons);
                    out.push(Anchor { area, id, screen, marker });
                }
            }
        }
    }
    out
}

/// Place labels across all visible layers in one collision pass.
pub fn paint_labels(core: &mut Core, cx: &Cx, sz: [f64; 2], window: &mut Window, app: &mut App) {
    core.ls.labels_waiting.clear();
    let level = core.camera.level();
    let mut boxes = Vec::new();
    let mut texts = Vec::new();
    let mut reserved = Vec::new();
    for layer in (0..core.layers.len()).rev() {
        if !core.layers[layer].visible || !core.style(layer).has_labels() {
            continue;
        }
        let st = core.style(layer).clone();
        if core.prepared.mode == Mode::Geographic && level < f64::from(st.labels.min_zoom) {
            core.ls.labels_waiting.push((layer, st.labels.min_zoom));
            continue;
        }
        let col =
            st.labels.column.as_ref().and_then(|c| core.layers[layer].columns.iter().position(|n| n == c));
        let mut cands = anchors(core, layer, cx, sz, &mut reserved);
        let limit = arc::budget(st.tiling.point_budget, st.tiling.keep_every_feature);
        // Stable priority within each layer keeps the same labels visible while panning.
        let cmp = |a: &Anchor, b: &Anchor| b.area.total_cmp(&a.area).then(a.id.cmp(&b.id));
        if cands.len() > limit {
            core.ls.thinned.insert(layer, (limit, cands.len()));
            cands.select_nth_unstable_by(limit, cmp);
            cands.truncate(limit);
        }
        cands.sort_unstable_by(cmp);
        let size_px = st.labels.size_px;
        let h = f64::from(size_px) + 4.0;
        for Anchor { id, screen, marker, .. } in cands {
            let f = &core.prepared.features[id];
            let Some(text) = labels::text(&core.source[f.src], col) else { continue };
            let w = labels::text_width(&text, size_px);
            let offset = if marker { labels::marker_offset(core.ls.radius_of[id]) } else { [0., 0.] };
            let [x, y] = labels::position(screen, offset, [w, h], sz);
            boxes.push(Candidate { id: texts.len(), x, y, w, h });
            texts.push((text, size_px, st.opacity));
        }
    }
    let pill = cx.colors.bg.opacity(0.78);
    for p in labels::place(&boxes, &reserved, sz, 3.0, 1_500) {
        let b = &boxes[p];
        let (text, size_px, opacity) = &texts[p];
        let r = Bounds { origin: cx.pt([b.x, b.y]), size: size(px(b.w as f32), px(b.h as f32)) };
        window.paint_quad(quad(r, Corners::all(px(3.0)), pill, px(0.0), pill, BorderStyle::default()));
        paint_text(
            window,
            app,
            text,
            cx.pt([b.x + 2., b.y + 1.5]),
            *size_px,
            cx.colors.fg.opacity(opacity.max(0.4)),
            false,
        );
    }
}
