//! Painting of the Arcs and Labels kinds, and the endpoint extraction behind arcs.
//!
//! Both honour the layer's tiling budget (`arc::budget`): more arcs or labels than the budget
//! in view are thinned evenly, unless "Keep every feature" is on.

use crate::arc::{self, ArcItem};
use crate::core::Core;
use crate::labels::{self, Candidate, Placer};
use crate::line_labels::PathLabel;
use crate::scene::{Cx, MARGIN, SlotInfo, circle, line_pieces, paint_text, stroke_path};
use crate::style::LayerKind;
use crate::world::{Mode, Part, for_each_part};
use gpui_kit::{App, BorderStyle, Bounds, Corners, Rgba, SharedString, TextRun, Window, hsla, px, quad, size};
use std::collections::HashSet;
use std::sync::Arc;

/// Endpoints of the arcs of `layer` (see `arc::endpoints`).
pub fn build_arcs(core: &Core, layer: usize) -> Vec<ArcItem> {
    let dest = core.style(layer).arcs.dest.as_ref().and_then(|n| core.layers.iter().position(|l| &l.name == n));
    arc::endpoints(&core.prepared, layer, dest, core.prepared.mode == Mode::Geographic)
}

/// The arcs of `layer`, built once per style version.
fn arcs_of(core: &mut Core, layer: usize) -> Arc<Vec<ArcItem>> {
    let ver = core.ls.style_version.get(layer).copied().unwrap_or(0);
    if let Some((v, a)) = core.ls.arcs.get(&layer)
        && *v == ver
    {
        return a.clone();
    }
    let a = Arc::new(build_arcs(core, layer));
    core.ls.arcs.insert(layer, (ver, a.clone()));
    a
}

/// Draw the Arcs layers.
pub fn paint_arcs(core: &mut Core, cx: &Cx, sz: [f64; 2], window: &mut Window) {
    let geographic = core.prepared.mode == Mode::Geographic;
    for layer in 0..core.layers.len() {
        if !core.layers[layer].visible || core.kind(layer) != LayerKind::Arcs {
            continue;
        }
        let items = arcs_of(core, layer);
        let st = core.style(layer).clone();
        let queries = core.copy_queries(&cx.t, sz, MARGIN);
        let mut seen: Vec<(f64, usize)> = Vec::new();
        for (k, rect) in &queries {
            for (i, a) in items.iter().enumerate() {
                if a.bbox.intersects(rect) {
                    seen.push((*k, i));
                }
            }
        }
        let wanted = seen.len();
        let limit = arc::budget(st.tiling.point_budget, st.tiling.keep_every_feature);
        let shown = arc::thin(&seen, limit);
        core.ls.thinned.insert(layer, (shown.len(), wanted));
        let info = SlotInfo::new(core);
        let rim = hsla(0.0, 0.0, 1.0, 0.9);
        for (k, i) in shown {
            let a = &items[i];
            let id = a.id as usize;
            let slot = core.slot(id);
            let color = info.color(slot).opacity(0.85 * st.opacity);
            let width = core.ls.width_of.get(id).copied().unwrap_or(1.5);
            let pts: Vec<[f64; 2]> =
                arc::world_path(geographic, a.o, a.d, None).iter().map(|c| cx.t.apply([c[0] + k, c[1]])).collect();
            stroke_path(cx, &pts, false, width, color, window);
            if let (Some(first), Some(last)) = (pts.first(), pts.last()) {
                circle(cx, *first, 2.5 + width / 2.0, color, 1.0, rim, window);
                circle(cx, *last, 2.5 + width / 2.0, color, 1.0, rim, window);
            }
        }
    }
}

/// Find one readable span among a feature's line strings.
fn line_label(cx: &Cx, k: f64, geometry: &theta_geo::Geometry, width: f64, size: f32, view: [f64; 2]) -> Option<PathLabel> {
    let mut result = None;
    let mut projection = Vec::new();
    for_each_part(geometry, &mut |piece| {
        if result.is_none() && let Part::Line(line) = piece {
            result = line_pieces(cx, k, line, &mut projection)
                .into_iter()
                .find_map(|piece| crate::line_labels::plan(&piece, width, f64::from(size), view));
        }
    });
    result
}

fn label_width(text: &str, size: f32, font: gpui_kit::Font, color: gpui_kit::Hsla, window: &mut Window) -> f64 {
    let run = TextRun { len: text.len(), font, color, background_color: None, underline: None, strikethrough: None };
    let line = window.text_system().shape_line(SharedString::from(text.to_owned()), px(size), &[run], None);
    f64::from(line.width / px(1.0))
}

/// Draw the Labels layers: greedy collision-avoided placement, biggest features first.
/// When a Follow line style is enabled, all label layers share collision state.
pub fn paint_labels(core: &mut Core, cx: &Cx, sz: [f64; 2], window: &mut Window, app: &mut App) {
    core.ls.labels_waiting.clear();
    let level = core.camera.level();
    let follow_lines = core.layers.iter().enumerate().any(|(i, l)| {
        l.visible && core.kind(i) == LayerKind::Labels && core.style(i).labels.follow_line
    });
    let mut shared_placer = Placer::default();
    let mut curves_left = 64;
    let mut attempts_left = 256;
    let mut vertices_left = 100_000;
    let mut new_rasters_left = 8;
    let mut deferred = false;
    let mut curved_features = HashSet::new();
    let ink = follow_lines.then(|| format!("#{:06x}", u32::from(Rgba::from(cx.colors.fg)) >> 8));
    let halo = follow_lines.then(|| format!("#{:06x}", u32::from(Rgba::from(cx.colors.bg)) >> 8));
    for layer in 0..core.layers.len() {
        if !core.layers[layer].visible || core.kind(layer) != LayerKind::Labels {
            continue;
        }
        let st = core.style(layer).clone();
        if core.prepared.mode == Mode::Geographic && level < f64::from(st.labels.min_zoom) {
            core.ls.labels_waiting.push((layer, st.labels.min_zoom));
            continue;
        }
        let col = st.labels.column.as_ref().and_then(|c| core.layers[layer].columns.iter().position(|n| n == c));
        let queries = core.copy_queries(&cx.t, sz, MARGIN);
        let mut ids: Vec<u32> = Vec::new();
        let mut cands: Vec<(f64, usize, f64, [f64; 2])> = Vec::new();
        let mut taken: HashSet<(u64, usize)> = HashSet::new();
        for (k, rect) in &queries {
            core.index.query_into(rect, &mut ids);
            for &i in &ids {
                let id = i as usize;
                let f = &core.prepared.features[id];
                if f.layer != layer || !taken.insert((k.to_bits(), id)) {
                    continue;
                }
                let area = f.bbox.width() * f.bbox.height() * cx.t.scale[0].abs() * cx.t.scale[1].abs();
                let c = f.bbox.center();
                cands.push((area, id, *k, cx.t.apply([c[0] + k, c[1]])));
            }
        }
        let wanted = cands.len();
        // Biggest features first, then by id, so the same labels win after a pan.
        cands.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let limit = arc::budget(st.tiling.point_budget, st.tiling.keep_every_feature);
        cands.truncate(limit);
        let size_px = st.labels.size_px;
        let h = f64::from(size_px) + 4.0;
        let pill = cx.colors.bg.opacity(0.78);
        let color = cx.colors.fg.opacity(st.opacity.max(0.4));
        let mut layer_placer = Placer::default();
        let placer = if follow_lines { &mut shared_placer } else { &mut layer_placer };
        let (mut considered, mut placed) = (0, 0);
        for (_, id, k, s) in cands {
            let f = &core.prepared.features[id];
            let src = &core.source[f.src];
            let text = match col {
                Some(c) => src.values.get(c).and_then(|v| v.text()),
                None => src.label.clone(),
            };
            let Some(text) = text.filter(|t| !t.trim().is_empty()) else { continue };
            if placed >= 1_500 {
                considered += 1;
                continue;
            }
            if st.labels.follow_line && f.kinds.lines && !f.kinds.polygons {
                if curves_left == 0 || attempts_left == 0 || f.vertices > vertices_left || f.vertices > 16_384
                    || curved_features.contains(&id) || text.len() > 512 || text.contains(['\n', '\r'])
                {
                    continue;
                }
                attempts_left -= 1;
                vertices_left -= f.vertices;
                let font = window.text_style().font();
                let width = label_width(&text, size_px, font.clone(), color, window);
                let geom = core.lod.pick(cx.t.lod_level(), id, &f.geom, f.vertices);
                let Some(label) = line_label(cx, k, &geom, width, size_px, sz) else { continue };
                considered += 1;
                let b = label.bounds;
                if !placer.accept(&b, sz, 3.0) { continue; }
                curves_left -= 1;
                curved_features.insert(id);
                placed += 1;
                let svg = label.svg(
                    &text, font.family.as_ref(), size_px, ink.as_deref().unwrap_or("#000"),
                    halo.as_deref().unwrap_or("#fff"), st.opacity.max(0.4),
                );
                let image = core.ls.curved_label_rasters.get_or_render(
                    svg, b, &mut new_rasters_left, &mut deferred, window, app,
                );
                if let Some(image) = image {
                    let r = Bounds { origin: cx.pt([b.x, b.y]), size: size(px(b.w as f32), px(b.h as f32)) };
                    let _ = window.paint_image(r, r, Corners::default(), image, 0, false);
                }
                continue;
            }
            considered += 1;
            let w = labels::text_width(&text, size_px);
            if !w.is_finite() { continue; }
            // A point's label sits beside the point; an area's label is centred on it.
            let is_point = f.kinds.points && !f.kinds.polygons;
            let (x, y) = if is_point { (s[0] + 8.0, s[1] - h / 2.0) } else { (s[0] - w / 2.0, s[1] - h / 2.0) };
            let b = Candidate { x, y, w, h };
            if !placer.accept(&b, sz, 3.0) { continue; }
            placed += 1;
            let r = Bounds { origin: cx.pt([x, y]), size: size(px(w as f32), px(h as f32)) };
            window.paint_quad(quad(r, Corners::all(px(3.0)), pill, px(0.0), pill, BorderStyle::default()));
            paint_text(window, app, &text, cx.pt([x + 2.0, y + 1.5]), size_px, color, false);
        }
        core.ls.thinned.insert(layer, (considered.min(limit), wanted));
    }
    if deferred {
        window.request_animation_frame();
    }
}
