//! Painting of the Arcs and Labels kinds, and the endpoint extraction behind arcs.
//!
//! Both honour the layer's tiling budget (`arc::budget`): more arcs or labels than the budget
//! in view are thinned evenly, unless "Keep every feature" is on.

use crate::arc::{self, ArcItem};
use crate::core::Core;
use crate::labels::{self, Candidate};
use crate::scene::{Cx, MARGIN, SlotInfo, circle, paint_text, stroke_path};
use crate::style::LayerKind;
use crate::world::Mode;
use gpui_kit::{App, BorderStyle, Bounds, Corners, Window, hsla, px, quad, size};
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

/// Draw the Labels layers: greedy collision-avoided placement, biggest features first.
pub fn paint_labels(core: &mut Core, cx: &Cx, sz: [f64; 2], window: &mut Window, app: &mut App) {
    core.ls.labels_waiting.clear();
    let level = core.camera.level();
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
        let mut cands: Vec<(f64, usize, [f64; 2], bool)> = Vec::new();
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
                cands.push((area, id, cx.t.apply([c[0] + k, c[1]]), f.kinds.points && !f.kinds.polygons));
            }
        }
        let wanted = cands.len();
        // Biggest features first, then by id, so the same labels win after a pan.
        cands.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let limit = arc::budget(st.tiling.point_budget, st.tiling.keep_every_feature);
        cands.truncate(limit);
        let size_px = st.labels.size_px;
        let h = f64::from(size_px) + 4.0;
        let mut texts: Vec<(usize, String, [f64; 2])> = Vec::new();
        let mut boxes: Vec<Candidate> = Vec::new();
        for (_, id, s, is_point) in cands {
            let f = &core.prepared.features[id];
            let src = &core.source[f.src];
            let text = match col {
                Some(c) => src.values.get(c).and_then(|v| v.text()),
                None => src.label.clone(),
            };
            let Some(text) = text.filter(|t| !t.trim().is_empty()) else { continue };
            let w = labels::text_width(&text, size_px);
            // A point's label sits beside the point; an area's label is centred on it.
            let (x, y) = if is_point { (s[0] + 8.0, s[1] - h / 2.0) } else { (s[0] - w / 2.0, s[1] - h / 2.0) };
            boxes.push(Candidate { id: texts.len(), x, y, w, h });
            texts.push((id, text, [x, y]));
        }
        core.ls.thinned.insert(layer, (texts.len().min(limit), wanted));
        let placed = labels::place(&boxes, sz, 3.0, 1_500);
        let pill = cx.colors.bg.opacity(0.78);
        for p in placed {
            let b = &boxes[p];
            let (_, text, at) = &texts[p];
            let r = Bounds { origin: cx.pt([at[0], at[1]]), size: size(px(b.w as f32), px(b.h as f32)) };
            window.paint_quad(quad(r, Corners::all(px(3.0)), pill, px(0.0), pill, BorderStyle::default()));
            paint_text(window, app, text, cx.pt([at[0] + 2.0, at[1] + 1.5]), size_px, cx.colors.fg.opacity(st.opacity.max(0.4)), false);
        }
    }
}
