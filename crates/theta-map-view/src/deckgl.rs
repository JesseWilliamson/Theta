//! "Open in deck.gl": a standalone HTML page with the visible layers' data and a mapping of
//! Theta's layer model onto deck.gl. The export keeps the camera scale and theme while
//! rendering query data without connecting to any tile service.
//!
//! Everything here is pure (no window, no I/O) so the mapping, the size estimate and the page
//! can be tested. The page loads deck.gl and MapLibre from jsDelivr at exact versions with
//! Subresource Integrity hashes (below); bumping a version means refetching the files and
//! recomputing the hashes: `openssl dgst -sha384 -binary FILE | openssl base64 -A`.

use crate::arc;
use crate::basemap::Basemap;
use crate::labels;
use crate::layers::Legend;
use crate::model::MapFeature;
use crate::ramp::PaletteId;
use crate::style::{BinValue, LayerKind, LayerStyle};
use crate::world::{Prepared, world_to_lon_lat};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::sync::Arc;
use theta_geo::Geometry;

/// deck.gl, `dist.min.js` of the `deck.gl` package (published 2026-10-28).
pub const DECK_VERSION: &str = "9.4.1";
/// SRI of that file.
pub const DECK_SRI: &str = "sha384-MgmfghaFhzRlOya+lTLbCWa1NESjFsHp55UTFgT7doYqkH8cvOGK/V8+5SyeryGb";
/// MapLibre GL JS (the UMD build; published 2026-04-23).
pub const MAPLIBRE_VERSION: &str = "5.24.0";
/// SRI of `dist/maplibre-gl.js`.
pub const MAPLIBRE_JS_SRI: &str = "sha384-5+cfbwT0iiub6VsQAdn6yz16nr6sDiQoHx6tm4O8OVYXHYOxcffFmCJBL0dgdvGp";
/// SRI of `dist/maplibre-gl.css`.
pub const MAPLIBRE_CSS_SRI: &str = "sha384-uTttxo/aOKbdE5RlD/SPzSDoDmNvGlUYPjONi2MN/b7c9HPSvW07OIuyP7uL6jxK";

/// A page above this size is slow to open: the export warns.
pub const WARN_BYTES: usize = 40 * 1024 * 1024;
/// A page above this size is refused: browsers fail to parse it.
pub const REFUSE_BYTES: usize = 200 * 1024 * 1024;
/// Layers with more features than this carry no tooltip table (only the row number).
pub const TOOLTIP_LIMIT: usize = 100_000;
/// An Auto point layer with more features than this is exported as columns of numbers.
pub const COLUMNAR_FROM: usize = 20_000;

const TEMPLATE: &str = include_str!("deck_template.html");

/// How a layer's data is embedded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// A GeoJSON FeatureCollection.
    Geo,
    /// Parallel arrays (longitude, latitude, ...): compact for point sets.
    Cols,
}

/// One layer of the export.
#[derive(Clone, Debug)]
pub struct DeckLayerIn {
    /// Layer (geometry column) name.
    pub name: String,
    /// Shown when the page opens.
    pub visible: bool,
    /// The style.
    pub style: LayerStyle,
    /// Value column names.
    pub columns: Vec<String>,
    /// Only point geometry.
    pub only_points: bool,
    /// Colour of each class (a single entry when the layer has one colour).
    pub colors: Vec<[u8; 3]>,
    /// Index of the destination layer of an arcs layer.
    pub dest: Option<usize>,
}

/// Everything the page is built from; owned so it can move to a worker thread.
#[derive(Clone, Debug)]
pub struct DeckIn {
    /// The projected features.
    pub prepared: Arc<Prepared>,
    /// The rows' own data.
    pub source: Arc<Vec<MapFeature>>,
    /// Colour class per prepared feature.
    pub class_of: Vec<u8>,
    /// Stroke width per prepared feature.
    pub width_of: Vec<f32>,
    /// Marker radius per prepared feature.
    pub radius_of: Vec<f32>,
    /// The layers.
    pub layers: Vec<DeckLayerIn>,
    /// Legends of the visible layers.
    pub legends: Vec<Legend>,
    /// The basemap in force.
    pub basemap: Basemap,
    /// Initial view: longitude, latitude, zoom (512-px tile convention, as in the app).
    pub view: [f64; 3],
    /// Clockwise bearing from north and tilt from vertical in degrees.
    pub bearing: f64,
    pub pitch: f64,
    /// Page title.
    pub title: String,
}

/// The deck.gl layer class and data form for a Theta layer.
pub fn layer_class(kind: LayerKind, only_points: bool, features: usize) -> (&'static str, Form) {
    match kind {
        LayerKind::Auto if only_points && features > COLUMNAR_FROM => ("ScatterplotLayer", Form::Cols),
        LayerKind::Auto | LayerKind::Lines => ("GeoJsonLayer", Form::Geo),
        LayerKind::Points => ("ScatterplotLayer", Form::Cols),
        LayerKind::Heatmap => ("HeatmapLayer", Form::Cols),
        LayerKind::Hexagons | LayerKind::Clusters => ("HexagonLayer", Form::Cols),
        LayerKind::Grid => ("ScreenGridLayer", Form::Cols),
        LayerKind::Arcs => ("ArcLayer", Form::Cols),
        LayerKind::Labels => ("TextLayer", Form::Cols),
    }
}

/// Metres per screen pixel at `zoom` (512-px tiles) and latitude `lat`.
pub fn metres_per_pixel(zoom: f64, lat: f64) -> f64 {
    78_271.516_964 * lat.to_radians().cos().abs().max(0.05) / zoom.exp2()
}

fn aggregation(v: BinValue) -> &'static str {
    match v {
        BinValue::Count | BinValue::Sum => "SUM",
        BinValue::Mean => "MEAN",
        BinValue::Min => "MIN",
        BinValue::Max => "MAX",
    }
}

fn ramp(p: PaletteId, n: usize, reversed: bool) -> Vec<Vec<u8>> {
    p.classes(n, reversed).into_iter().map(|c| vec![c[0], c[1], c[2]]).collect()
}

/// The deck.gl layer props that depend on the style (the data accessors are in the page).
pub fn layer_props(style: &LayerStyle, view: [f64; 3]) -> Value {
    let mpp = metres_per_pixel(view[2], view[1]);
    match style.kind {
        LayerKind::Auto => {
            json!({ "opacity": style.opacity, "filled": style.fill, "fillAlpha": 0.35, "strokeOnly": false })
        }
        LayerKind::Lines => {
            json!({ "opacity": style.opacity, "filled": false, "fillAlpha": 0.0, "strokeOnly": true })
        }
        LayerKind::Points => json!({ "opacity": style.opacity, "radius": style.points.radius_px }),
        LayerKind::Heatmap => json!({
            "opacity": style.opacity,
            "radiusPixels": style.heatmap.radius_px,
            "intensity": style.heatmap.intensity,
            "threshold": style.heatmap.threshold,
            "colorRange": ramp(style.heatmap.palette, 6, style.heatmap.reversed),
        }),
        LayerKind::Hexagons => json!({
            "opacity": style.opacity * 0.85,
            // deck.gl sizes hexagons in metres: the app's pixel width across the flats at the initial zoom.
            "radius": (f64::from(style.bins.cell_px) / 3f64.sqrt() * mpp).round().max(1.0),
            "coverage": 0.96,
            "aggregation": aggregation(style.bins.value),
            "colorRange": ramp(style.bins.palette, style.bins.classes, style.bins.reversed),
        }),
        LayerKind::Clusters => json!({
            "opacity": style.opacity * 0.88,
            "radius": (f64::from(style.clusters.radius_px) / 2.0 * mpp).round().max(1.0),
            "coverage": 0.9,
            "aggregation": "SUM",
            "colorRange": ramp(PaletteId::Viridis, 6, false),
        }),
        LayerKind::Grid => json!({
            "opacity": style.opacity * 0.85,
            "cellSizePixels": style.bins.cell_px,
            "aggregation": aggregation(style.bins.value),
            "colorRange": ramp(style.bins.palette, style.bins.classes, style.bins.reversed),
        }),
        LayerKind::Arcs => json!({ "opacity": style.opacity, "width": style.stroke_width + 0.5 }),
        LayerKind::Labels => json!({ "opacity": 1.0, "size": style.labels.size_px, "anchor": "middle" }),
    }
}

/// Native PMTiles rendering stays in Theta. Shared HTML only embeds the visible data layers.
fn basemap_style(b: &Basemap) -> Value {
    let bg = if b.dark { "#14161a" } else { "#e9edf1" };
    json!({
        "version": 8,
        "sources": {},
        "layers": [{"id": "background", "type": "background", "paint": {"background-color": bg}}]
    })
}

// ---- number and geometry writers -------------------------------------------------------

fn num(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push_str("null");
        return;
    }
    let start = out.len();
    let _ = write!(out, "{v:.5}");
    if out[start..].contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    if &out[start..] == "-0" {
        out.truncate(start);
        out.push('0');
    }
}

fn array(out: &mut String, vals: impl Iterator<Item = f64>) {
    out.push('[');
    for (i, v) in vals.enumerate() {
        if i > 0 {
            out.push(',');
        }
        num(out, v);
    }
    out.push(']');
}

fn position(out: &mut String, w: [f64; 2]) {
    let c = world_to_lon_lat(w);
    out.push('[');
    num(out, c[0]);
    out.push(',');
    num(out, c[1]);
    out.push(']');
}

fn positions(out: &mut String, cs: &[[f64; 2]]) {
    out.push('[');
    for (i, c) in cs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        position(out, *c);
    }
    out.push(']');
}

fn rings(out: &mut String, rs: &[Vec<[f64; 2]>]) {
    out.push('[');
    for (i, r) in rs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        positions(out, r);
    }
    out.push(']');
}

/// A geometry in world coordinates as GeoJSON in lon/lat.
fn geometry(out: &mut String, g: &Geometry) {
    match g {
        Geometry::Point(None) => out.push_str("null"),
        Geometry::Point(Some(c)) => {
            out.push_str("{\"type\":\"Point\",\"coordinates\":");
            position(out, *c);
            out.push('}');
        }
        Geometry::MultiPoint(ps) => {
            out.push_str("{\"type\":\"MultiPoint\",\"coordinates\":");
            positions(out, ps);
            out.push('}');
        }
        Geometry::LineString(l) => {
            out.push_str("{\"type\":\"LineString\",\"coordinates\":");
            positions(out, l);
            out.push('}');
        }
        Geometry::MultiLineString(ls) => {
            out.push_str("{\"type\":\"MultiLineString\",\"coordinates\":");
            rings(out, ls);
            out.push('}');
        }
        Geometry::Polygon(rs) => {
            out.push_str("{\"type\":\"Polygon\",\"coordinates\":");
            rings(out, rs);
            out.push('}');
        }
        Geometry::MultiPolygon(ps) => {
            out.push_str("{\"type\":\"MultiPolygon\",\"coordinates\":[");
            for (i, p) in ps.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                rings(out, p);
            }
            out.push_str("]}");
        }
        Geometry::GeometryCollection(gs) => {
            out.push_str("{\"type\":\"GeometryCollection\",\"geometries\":[");
            for (i, g) in gs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                geometry(out, g);
            }
            out.push_str("]}");
        }
    }
}

fn json_str(out: &mut String, s: &str) {
    out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()));
}

// ---- building ----------------------------------------------------------------------------

fn color_of(inp: &DeckIn, layer: &DeckLayerIn, id: usize) -> [u8; 3] {
    let k = usize::from(inp.class_of.get(id).copied().unwrap_or(0));
    layer.colors.get(k.min(layer.colors.len().saturating_sub(1))).copied().unwrap_or([128, 128, 128])
}

fn ids_of(inp: &DeckIn, li: usize) -> Vec<usize> {
    inp.prepared.features.iter().enumerate().filter(|(_, f)| f.layer == li).map(|(i, _)| i).collect()
}

/// The numeric values of column `name` of layer `li` for the features `feat`, as JSON numbers
/// (`null` for missing).
fn column_values(inp: &DeckIn, layer: &DeckLayerIn, name: Option<&String>, feat: &[usize]) -> Option<String> {
    let col = layer.columns.iter().position(|c| Some(c) == name)?;
    let mut s = String::new();
    s.push('[');
    for (i, &f) in feat.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let v = inp.source[inp.prepared.features[f].src].values.get(col).and_then(|v| v.num());
        num(&mut s, v.unwrap_or(f64::NAN));
    }
    s.push(']');
    Some(s)
}

fn tooltip_table(inp: &DeckIn, layer: &DeckLayerIn, feat: &[usize]) -> Option<String> {
    if feat.len() > TOOLTIP_LIMIT {
        return None;
    }
    let mut s = String::from("{\"cols\":");
    s.push_str(&serde_json::to_string(&layer.columns).ok()?);
    s.push_str(",\"labels\":[");
    for (i, &f) in feat.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        match &inp.source[inp.prepared.features[f].src].label {
            Some(l) => json_str(&mut s, l),
            None => s.push_str("null"),
        }
    }
    s.push_str("],\"rows\":[");
    for (i, &f) in feat.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('[');
        for (j, v) in inp.source[inp.prepared.features[f].src].values.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            match v.text() {
                Some(t) => json_str(&mut s, &t),
                None => s.push_str("null"),
            }
        }
        s.push(']');
    }
    s.push_str("]}");
    Some(s)
}

fn geo_data(inp: &DeckIn, layer: &DeckLayerIn, li: usize) -> (String, usize) {
    let mut out = String::from("{\"type\":\"FeatureCollection\",\"features\":[");
    let mut n = 0;
    let lines_only = layer.style.kind == LayerKind::Lines;
    for id in ids_of(inp, li) {
        let f = &inp.prepared.features[id];
        if lines_only && !f.kinds.lines {
            continue;
        }
        if n > 0 {
            out.push(',');
        }
        n += 1;
        let src = &inp.source[f.src];
        let c = color_of(inp, layer, id);
        out.push_str("{\"type\":\"Feature\",\"geometry\":");
        geometry(&mut out, &f.geom);
        let _ = write!(out, ",\"properties\":{{\"_c\":[{},{},{}],\"_w\":", c[0], c[1], c[2]);
        num(&mut out, f64::from(inp.width_of.get(id).copied().unwrap_or(1.5)));
        out.push_str(",\"_r\":");
        num(&mut out, f64::from(inp.radius_of.get(id).copied().unwrap_or(5.0)));
        if let Some(l) = &src.label {
            out.push_str(",\"_label\":");
            json_str(&mut out, l);
        }
        for (k, v) in &src.properties {
            out.push(',');
            json_str(&mut out, k);
            out.push(':');
            json_str(&mut out, v);
        }
        out.push_str("}}");
    }
    out.push_str("]}");
    (out, n)
}

/// Columnar data of a layer and its feature count.
type ArcCols = (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>, Vec<usize>);

fn cols_data(inp: &DeckIn, layer: &DeckLayerIn, li: usize) -> (String, usize, Vec<usize>) {
    let geographic = true;
    let st = &layer.style;
    let mut out = String::new();
    let (lon, lat, lon2, lat2, feat): ArcCols = if st.kind == LayerKind::Arcs {
        let items = arc::endpoints(&inp.prepared, li, layer.dest, geographic);
        let mut cols = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for a in &items {
            let (o, d) = (world_to_lon_lat(a.o), world_to_lon_lat(a.d));
            cols.0.push(o[0]);
            cols.1.push(o[1]);
            cols.2.push(d[0]);
            cols.3.push(d[1]);
            cols.4.push(a.id as usize);
        }
        cols
    } else {
        let set = crate::agg::point_set(&inp.prepared, li);
        let ll: Vec<[f64; 2]> = set.xy.iter().map(|w| world_to_lon_lat(*w)).collect();
        (
            ll.iter().map(|c| c[0]).collect(),
            ll.iter().map(|c| c[1]).collect(),
            Vec::new(),
            Vec::new(),
            set.feat.iter().map(|f| *f as usize).collect(),
        )
    };
    let n = feat.len();
    let _ = write!(out, "{{\"n\":{n},\"lon\":");
    array(&mut out, lon.iter().copied());
    out.push_str(",\"lat\":");
    array(&mut out, lat.iter().copied());
    if st.kind == LayerKind::Arcs {
        out.push_str(",\"lon2\":");
        array(&mut out, lon2.iter().copied());
        out.push_str(",\"lat2\":");
        array(&mut out, lat2.iter().copied());
    }
    // Colour classes (small integers) instead of three numbers per point.
    if layer.colors.len() > 1 {
        out.push_str(",\"cls\":[");
        for (i, &f) in feat.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{}", inp.class_of.get(f).copied().unwrap_or(0));
        }
        out.push(']');
    }
    match st.kind {
        LayerKind::Heatmap => {
            if let Some(w) = column_values(inp, layer, st.heatmap.weight.as_ref(), &feat) {
                out.push_str(",\"w\":");
                out.push_str(&w);
            }
        }
        LayerKind::Hexagons | LayerKind::Grid => {
            if st.bins.value != BinValue::Count
                && let Some(w) = column_values(inp, layer, st.bins.column.as_ref(), &feat)
            {
                out.push_str(",\"w\":");
                out.push_str(&w);
            }
        }
        LayerKind::Arcs if st.arcs.width_by.is_some() => {
            out.push_str(",\"w\":");
            array(&mut out, feat.iter().map(|&f| f64::from(inp.width_of.get(f).copied().unwrap_or(1.5))));
        }
        LayerKind::Points if st.points.radius_by.is_some() => {
            out.push_str(",\"r\":");
            array(&mut out, feat.iter().map(|&f| f64::from(inp.radius_of.get(f).copied().unwrap_or(5.0))));
        }
        LayerKind::Auto if st.points.radius_by.is_some() => {
            out.push_str(",\"r\":");
            array(&mut out, feat.iter().map(|&f| f64::from(inp.radius_of.get(f).copied().unwrap_or(5.0))));
        }
        LayerKind::Labels => {
            let col = st.labels.column.as_ref().and_then(|c| layer.columns.iter().position(|n| n == c));
            out.push_str(",\"text\":[");
            for (i, &f) in feat.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let src = &inp.source[inp.prepared.features[f].src];
                let t = labels::text(src, col);
                json_str(&mut out, &t.unwrap_or_default());
            }
            out.push(']');
        }
        _ => {}
    }
    // The row in the result, for the tooltip of aggregated and large layers.
    out.push_str(",\"row\":");
    array(&mut out, feat.iter().map(|&f| inp.prepared.features[f].row as f64));
    out.push('}');
    (out, n, feat)
}

/// Keep the labels nested under the exported geometry so one toggle controls
/// both. Emit compact rows instead of duplicating the feature properties.
fn label_overlay(out: &mut String, inp: &DeckIn, layer: &DeckLayerIn, li: usize) {
    let st = &layer.style;
    let col = st.labels.column.as_ref().and_then(|c| layer.columns.iter().position(|n| n == c));
    let _ =
        write!(out, r#","labels":{{"minZoom":{},"size":{},"rows":["#, st.labels.min_zoom, st.labels.size_px);
    let mut first = true;
    let mut push = |id: usize, xy| {
        let f = &inp.prepared.features[id];
        let Some(text) = labels::text(&inp.source[f.src], col) else { return };
        if !first {
            out.push(',');
        }
        first = false;
        let [lon, lat] = world_to_lon_lat(xy);
        out.push('[');
        num(out, lon);
        out.push(',');
        num(out, lat);
        out.push(',');
        json_str(out, &text);
        // The exported point symbol is a circle even for a native pin.
        if st.kind == LayerKind::Points || (st.kind == LayerKind::Auto && f.kinds.points) {
            out.push(',');
            num(out, f64::from(inp.radius_of.get(id).copied().unwrap_or(st.points.radius_px)));
        }
        out.push(']');
    };
    if st.kind == LayerKind::Arcs {
        for a in arc::endpoints(&inp.prepared, li, layer.dest, true) {
            let path = arc::world_path(true, a.o, a.d, Some(2));
            push(a.id as usize, path[path.len() / 2]);
        }
    } else {
        for id in ids_of(inp, li) {
            let f = &inp.prepared.features[id];
            if st.kind != LayerKind::Lines || f.kinds.lines {
                push(id, f.bbox.center());
            }
        }
    }
    out.push_str("]}");
}

/// A rough size of the page in bytes, from the data alone (no JSON is built): good enough to
/// warn or refuse before doing the work. See the test that compares it with real pages.
pub fn estimate_bytes(inp: &DeckIn) -> usize {
    let mut total = TEMPLATE.len() + 4_000;
    for (li, layer) in inp.layers.iter().enumerate() {
        if !layer.visible {
            continue;
        }
        let ids = ids_of(inp, li);
        if layer.style.has_labels() && layer.style.kind != LayerKind::Labels {
            let col =
                layer.style.labels.column.as_ref().and_then(|c| layer.columns.iter().position(|n| n == c));
            for &id in &ids {
                let src = &inp.source[inp.prepared.features[id].src];
                total += labels::text(src, col).map_or(0, |t| t.len() + 34);
            }
        }
        let (_, form) = layer_class(layer.style.kind, layer.only_points, ids.len());
        match form {
            Form::Geo => {
                for id in &ids {
                    let f = &inp.prepared.features[*id];
                    let src = &inp.source[f.src];
                    let props: usize =
                        src.properties.iter().map(|(k, v)| k.len() + v.len() + 6).sum::<usize>()
                            + src.label.as_ref().map_or(0, |l| l.len() + 12);
                    total += 150 + f.vertices * 20 + props;
                }
            }
            Form::Cols => {
                let arcs = layer.style.kind == LayerKind::Arcs;
                let n = ids.len();
                let per = 24 + if arcs { 24 } else { 0 } + if layer.colors.len() > 1 { 2 } else { 0 } + 8;
                total += n * per;
                if n <= TOOLTIP_LIMIT {
                    for id in &ids {
                        let src = &inp.source[inp.prepared.features[*id].src];
                        total += 8 + src.label.as_ref().map_or(4, |l| l.len() + 3);
                        total +=
                            src.values.iter().map(|v| v.text().map_or(5, |t| t.len() + 3)).sum::<usize>();
                    }
                }
                if layer.style.kind == LayerKind::Labels {
                    total += n * 14;
                }
            }
        }
    }
    total
}

/// `file://` URL of `path`, percent-encoded so a space or a non-ASCII name still opens.
pub fn file_url(path: &std::path::Path) -> String {
    let mut out = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'_' | b'-' | b'~' => {
                out.push(char::from(b))
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// How many pages "Open in deck.gl" keeps in the cache folder.
const KEEP_PAGES: usize = 5;

/// Write `html` to `<cache>/theta/deck/theta-map-<seconds>.html`, keeping only the newest few
/// pages, and return the path.
pub fn write_deck_page(html: &str) -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::var_os("THETA_CACHE_DIR")
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("theta")
        .join("deck");
    std::fs::create_dir_all(&dir)?;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = dir.join(format!("theta-map-{secs}.html"));
    std::fs::write(&path, html)?;
    let mut old: Vec<_> = std::fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("theta-map-") && n.ends_with(".html"))
        })
        .collect();
    old.sort();
    let drop = old.len().saturating_sub(KEEP_PAGES);
    for p in old.into_iter().take(drop) {
        let _ = std::fs::remove_file(p);
    }
    Ok(path)
}

/// What to do about a page of `bytes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Fine.
    Ok,
    /// Works, but slowly; the text says so.
    Warn(String),
    /// Too big; the text says why and what to do.
    Refuse(String),
}

/// Megabytes for messages: `83 MB`.
pub fn mb(bytes: usize) -> String {
    format!("{} MB", (bytes as f64 / 1_048_576.0).round().max(1.0))
}

/// Judge a page size.
pub fn verdict(bytes: usize) -> Verdict {
    if bytes > REFUSE_BYTES {
        Verdict::Refuse(format!(
            "This page would be about {}, more than a browser can open. Hide layers, narrow the query or switch big layers to heatmaps with fewer rows.",
            mb(bytes)
        ))
    } else if bytes > WARN_BYTES {
        Verdict::Warn(format!("This page is about {}: a browser may take a while to open it.", mb(bytes)))
    } else {
        Verdict::Ok
    }
}

fn note_for(layer: &DeckLayerIn, cls: &str) -> Option<String> {
    match layer.style.kind {
        LayerKind::Clusters => Some("Clusters are drawn as hexagons here.".into()),
        LayerKind::Hexagons => Some("Hexagon size is in metres, fixed at the opening zoom.".into()),
        LayerKind::Labels if cls == "TextLayer" => None,
        _ => None,
    }
}

/// Build the page. Refuses when the estimate is over [`REFUSE_BYTES`] or there is nothing
/// visible to show.
pub fn build(inp: &DeckIn) -> Result<String, String> {
    if !inp.layers.iter().any(|l| l.visible) {
        return Err("There is no visible layer to export.".into());
    }
    if let Verdict::Refuse(m) = verdict(estimate_bytes(inp)) {
        return Err(m);
    }
    let mut layers = String::from("[");
    let mut first = true;
    for (li, layer) in inp.layers.iter().enumerate() {
        if !layer.visible {
            continue;
        }
        let n_features = inp.prepared.features.iter().filter(|f| f.layer == li).count();
        let (cls, form) = layer_class(layer.style.kind, layer.only_points, n_features);
        let (data, n, tip) = match form {
            Form::Geo => {
                let (d, n) = geo_data(inp, layer, li);
                (d, n, None)
            }
            Form::Cols => {
                let (d, n, feat) = cols_data(inp, layer, li);
                let tip = if layer.style.kind == LayerKind::Labels {
                    None
                } else {
                    tooltip_table(inp, layer, &feat)
                };
                (d, n, tip)
            }
        };
        let swatch = layer.colors.first().copied().unwrap_or([128, 128, 128]);
        let min_zoom = (layer.style.kind == LayerKind::Labels).then_some(layer.style.labels.min_zoom);
        let meta = json!({
            "id": format!("layer-{li}"),
            "name": layer.name,
            "kind": layer.style.kind.label(),
            "cls": cls,
            "visible": true,
            "props": layer_props(&layer.style, inp.view),
            "palette": layer.colors.iter().map(|c| vec![c[0], c[1], c[2]]).collect::<Vec<_>>(),
            "swatch": swatch,
            "minZoom": min_zoom,
            "note": note_for(layer, cls),
            "count": n,
        });
        let mut meta = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
        meta.pop(); // the closing brace: data and tooltip follow
        if !first {
            layers.push(',');
        }
        first = false;
        layers.push_str(&meta);
        layers.push_str(",\"data\":");
        layers.push_str(&data);
        if layer.style.has_labels() && layer.style.kind != LayerKind::Labels {
            label_overlay(&mut layers, inp, layer, li);
        }
        if let Some(t) = tip {
            layers.push_str(",\"tip\":");
            layers.push_str(&t);
        }
        layers.push('}');
    }
    layers.push(']');
    let legends: Vec<Value> = inp
        .legends
        .iter()
        .map(|l| match &l.body {
            crate::layers::LegendBody::Classes(es) => {
                json!({ "title": l.title, "classes": es.iter().map(|(c, t)| json!([[c[0], c[1], c[2]], t])).collect::<Vec<_>>() })
            }
            crate::layers::LegendBody::Gradient { colors, low, high } => json!({
                "title": l.title,
                "gradient": colors.iter().map(|c| vec![c[0], c[1], c[2]]).collect::<Vec<_>>(),
                "low": low, "high": high,
            }),
        })
        .collect();
    let head = json!({
        "view": {
            "lon": inp.view[0], "lat": inp.view[1], "zoom": inp.view[2],
            "pitch": inp.pitch, "bearing": inp.bearing,
        },
        "dark": inp.basemap.dark,
        "style": basemap_style(&inp.basemap),
        "legends": legends,
    });
    let mut spec = serde_json::to_string(&head).map_err(|e| e.to_string())?;
    spec.pop();
    spec.push_str(",\"layers\":");
    spec.push_str(&layers);
    spec.push('}');
    // Inside a script element only `<` can end the data early (`</script>`).
    let spec = spec.replace('<', "\\u003c");
    let title = inp.title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    Ok(TEMPLATE
        .replace("%%THEME%%", if inp.basemap.dark { "dark" } else { "light" })
        .replace("%%TITLE%%", &title)
        .replace("%%MAPLIBRE_VERSION%%", MAPLIBRE_VERSION)
        .replace("%%MAPLIBRE_CSS_SRI%%", MAPLIBRE_CSS_SRI)
        .replace("%%MAPLIBRE_JS_SRI%%", MAPLIBRE_JS_SRI)
        .replace("%%DECK_VERSION%%", DECK_VERSION)
        .replace("%%DECK_SRI%%", DECK_SRI)
        .replace("%%SPEC%%", &spec))
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::model::{MapLayer, MapValue};
    use crate::world::prepare;
    use theta_geo::Feature;

    fn point(i: usize, row: usize, layer: usize, lon: f64, lat: f64, w: f64) -> MapFeature {
        MapFeature {
            feature: Feature::new(Geometry::Point(Some([lon, lat])), Some(4326)),
            row,
            label: Some(format!("P{i}")),
            properties: vec![("kind".into(), "shop".into())],
            values: vec![MapValue::Num(w), MapValue::Text("shop".into())],
            layer,
        }
    }

    fn input(kind: LayerKind, n: usize) -> DeckIn {
        let feats: Vec<MapFeature> =
            (0..n).map(|i| point(i, i, 0, 4.0 + i as f64 * 0.01, 52.0 + i as f64 * 0.01, i as f64)).collect();
        let prepared = Arc::new(prepare(&feats));
        let mut style = LayerStyle::default();
        style.kind = kind;
        let layer = MapLayer::new("geom", vec!["w".into(), "kind".into()]);
        DeckIn {
            class_of: vec![0; prepared.features.len()],
            width_of: vec![1.5; prepared.features.len()],
            radius_of: vec![5.0; prepared.features.len()],
            prepared,
            source: Arc::new(feats),
            layers: vec![DeckLayerIn {
                name: layer.name,
                visible: true,
                style,
                columns: layer.columns,
                only_points: true,
                colors: vec![[10, 20, 30]],
                dest: None,
            }],
            legends: vec![],
            basemap: crate::basemap::selected(&Default::default()),
            view: [4.0, 52.0, 8.0],
            bearing: -15.0,
            pitch: 38.0,
            title: "Result <map>".into(),
        }
    }

    fn spec_of(html: &str) -> Value {
        let tag = "<script id=\"spec\" type=\"application/json\">";
        let a = html.find(tag).unwrap() + tag.len();
        let b = html[a..].find("</script>").unwrap() + a;
        serde_json::from_str(&html[a..b]).expect("the embedded data is valid JSON")
    }

    #[test]
    fn every_kind_maps_to_the_deck_layer_the_brief_names() {
        let cases = [
            (LayerKind::Auto, false, 10, "GeoJsonLayer"),
            (LayerKind::Lines, false, 10, "GeoJsonLayer"),
            (LayerKind::Points, true, 10, "ScatterplotLayer"),
            (LayerKind::Heatmap, true, 10, "HeatmapLayer"),
            (LayerKind::Hexagons, true, 10, "HexagonLayer"),
            (LayerKind::Grid, true, 10, "ScreenGridLayer"),
            (LayerKind::Clusters, true, 10, "HexagonLayer"),
            (LayerKind::Arcs, false, 10, "ArcLayer"),
            (LayerKind::Labels, true, 10, "TextLayer"),
        ];
        for (kind, pts, n, want) in cases {
            assert_eq!(layer_class(kind, pts, n).0, want, "{kind:?}");
        }
        assert_eq!(layer_class(LayerKind::Auto, true, COLUMNAR_FROM + 1), ("ScatterplotLayer", Form::Cols));
        assert_eq!(layer_class(LayerKind::Auto, false, COLUMNAR_FROM + 1).1, Form::Geo);
        assert_eq!(layer_class(LayerKind::Heatmap, true, 5).1, Form::Cols);
        assert_eq!(LayerKind::ALL.len(), 9, "a new kind needs a mapping here");
    }

    #[test]
    fn props_carry_the_style() {
        let mut s = LayerStyle::default();
        s.kind = LayerKind::Heatmap;
        s.heatmap.radius_px = 33.0;
        s.heatmap.intensity = 2.5;
        let p = layer_props(&s, [0.0, 0.0, 5.0]);
        assert_eq!(p["radiusPixels"], 33.0);
        assert_eq!(p["intensity"], 2.5);
        assert_eq!(p["colorRange"].as_array().unwrap().len(), 6);
        s.kind = LayerKind::Grid;
        s.bins.value = BinValue::Mean;
        s.bins.cell_px = 40.0;
        let p = layer_props(&s, [0.0, 0.0, 5.0]);
        assert_eq!((p["aggregation"].as_str(), p["cellSizePixels"].as_f64()), (Some("MEAN"), Some(40.0)));
        s.kind = LayerKind::Hexagons;
        let near = layer_props(&s, [0.0, 0.0, 10.0])["radius"].as_f64().unwrap();
        let far = layer_props(&s, [0.0, 0.0, 5.0])["radius"].as_f64().unwrap();
        assert!(far > near * 20.0, "radius in metres scales with the zoom: {near} {far}");
        s.kind = LayerKind::Labels;
        s.labels.size_px = 15.0;
        assert_eq!(layer_props(&s, [0.0, 0.0, 5.0])["size"], 15.0);
    }

    #[test]
    fn shared_pages_preserve_meridian_zoom_and_colours_without_any_tile_requests() {
        for b in crate::basemap::builtins() {
            let mut inp = input(LayerKind::Points, 3);
            inp.basemap = b;
            let html = build(&inp).unwrap();
            let spec = spec_of(&html);
            let bg = if inp.basemap.dark { "#14161a" } else { "#e9edf1" };
            assert_eq!(spec["style"]["sources"], json!({}));
            assert_eq!(spec["style"]["layers"][0]["paint"]["background-color"], bg);
            assert_eq!(spec["view"]["zoom"], inp.view[2]);
            assert_eq!(spec["view"]["bearing"], inp.bearing);
            assert_eq!(spec["view"]["pitch"], inp.pitch);
            assert_eq!(spec["dark"], inp.basemap.dark);
            assert!(!html.contains(".pmtiles"));
        }
    }

    #[test]
    fn page_pins_exact_versions_with_integrity_hashes() {
        let html = build(&input(LayerKind::Points, 3)).unwrap();
        assert!(html.contains(&format!("maplibre-gl@{MAPLIBRE_VERSION}/dist/maplibre-gl.js")));
        assert!(html.contains(&format!("deck.gl@{DECK_VERSION}/dist.min.js")));
        for sri in [DECK_SRI, MAPLIBRE_JS_SRI, MAPLIBRE_CSS_SRI] {
            assert!(sri.starts_with("sha384-") && sri.len() == 7 + 64, "{sri}");
            assert!(html.contains(&format!("integrity=\"{sri}\"")));
        }
        assert!(html.matches("crossorigin=\"anonymous\"").count() >= 3);
        assert!(!html.contains("%%"), "every placeholder is filled");
        for v in [DECK_VERSION, MAPLIBRE_VERSION] {
            assert!(
                v.split('.').count() == 3 && v.chars().all(|c| c.is_ascii_digit() || c == '.'),
                "exact version: {v}"
            );
        }
    }

    #[test]
    fn page_embeds_columnar_points_with_tooltip_rows_and_escapes_the_title() {
        let html = build(&input(LayerKind::Points, 4)).unwrap();
        assert!(html.contains("<title>Result &lt;map&gt;</title>"));
        let spec = spec_of(&html);
        let l = &spec["layers"][0];
        assert_eq!(l["cls"], "ScatterplotLayer");
        assert_eq!(l["data"]["n"], 4);
        assert_eq!(l["data"]["lon"].as_array().unwrap().len(), 4);
        assert!((l["data"]["lon"][1].as_f64().unwrap() - 4.01).abs() < 1e-6);
        assert_eq!(l["tip"]["cols"], json!(["w", "kind"]));
        assert_eq!(l["tip"]["rows"][2], json!(["2", "shop"]));
        assert_eq!(l["tip"]["labels"][3], "P3");
        assert_eq!(l["data"]["row"], json!([0, 1, 2, 3]));
        assert_eq!(spec["style"]["sources"], json!({}));
    }

    #[test]
    fn page_embeds_geojson_for_auto_layers_with_row_properties() {
        let mut inp = input(LayerKind::Auto, 2);
        inp.layers[0].only_points = false; // not a big point set: keep GeoJSON
        let spec = spec_of(&build(&inp).unwrap());
        let l = &spec["layers"][0];
        assert_eq!(l["cls"], "GeoJsonLayer");
        let f = &l["data"]["features"][1];
        assert_eq!(f["geometry"]["type"], "Point");
        assert!((f["geometry"]["coordinates"][1].as_f64().unwrap() - 52.01).abs() < 1e-6);
        assert_eq!(f["properties"]["kind"], "shop");
        assert_eq!(f["properties"]["_label"], "P1");
        assert_eq!(f["properties"]["_c"], json!([10, 20, 30]));
    }

    #[test]
    fn weights_arcs_and_labels_are_embedded() {
        let mut inp = input(LayerKind::Heatmap, 3);
        inp.layers[0].style.heatmap.weight = Some("w".into());
        let spec = spec_of(&build(&inp).unwrap());
        assert_eq!(spec["layers"][0]["data"]["w"], json!([0, 1, 2]));

        let mut inp = input(LayerKind::Labels, 2);
        inp.layers[0].style.labels.column = Some("kind".into());
        inp.layers[0].style.labels.min_zoom = 7.0;
        let spec = spec_of(&build(&inp).unwrap());
        assert_eq!(spec["layers"][0]["data"]["text"], json!(["shop", "shop"]));
        assert_eq!(spec["layers"][0]["minZoom"], 7.0);
        assert!(spec["layers"][0]["tip"].is_null(), "labels carry no tooltip table");
    }

    #[test]
    fn attached_labels_leave_the_geometry_visible_below_the_text_threshold() {
        for kind in
            [LayerKind::Auto, LayerKind::Points, LayerKind::Heatmap, LayerKind::Hexagons, LayerKind::Clusters]
        {
            let mut inp = input(kind, 2);
            let st = &mut inp.layers[0].style;
            st.labels.column = Some("kind".into());
            st.labels.min_zoom = 9.;
            let spec = spec_of(&build(&inp).unwrap());
            let layer = &spec["layers"][0];
            assert_eq!(spec["layers"].as_array().unwrap().len(), 1);
            assert!(layer["minZoom"].is_null());
            assert_eq!(layer["labels"]["minZoom"], 9);
            assert_eq!(layer["labels"]["rows"][0][2], "shop");
        }
        let mut inp = input(LayerKind::Points, 1);
        inp.layers[0].style.labels.feature_name = true;
        let spec = spec_of(&build(&inp).unwrap());
        assert_eq!(spec["layers"][0]["labels"]["rows"][0], json!([4, 52, "P0", 5]));
    }

    #[test]
    fn arcs_between_two_layers_pair_the_points_of_the_same_row() {
        let mut feats = Vec::new();
        for i in 0..3 {
            feats.push(point(i, i, 0, 4.0 + i as f64, 52.0, 1.0));
            feats.push(point(i, i, 1, 139.0 + i as f64, 35.0, 1.0));
        }
        let prepared = Arc::new(prepare(&feats));
        let mut style = LayerStyle::default();
        style.kind = LayerKind::Arcs;
        let mk = |name: &str, dest| DeckLayerIn {
            name: name.into(),
            visible: true,
            style: style.clone(),
            columns: vec!["w".into(), "kind".into()],
            only_points: true,
            colors: vec![[1, 2, 3]],
            dest,
        };
        let inp = DeckIn {
            class_of: vec![0; prepared.features.len()],
            width_of: vec![2.0; prepared.features.len()],
            radius_of: vec![5.0; prepared.features.len()],
            prepared,
            source: Arc::new(feats),
            layers: vec![mk("origin", Some(1)), DeckLayerIn { visible: false, ..mk("dest", None) }],
            legends: vec![],
            basemap: crate::basemap::selected(&Default::default()),
            view: [0.0, 0.0, 2.0],
            bearing: 0.0,
            pitch: 0.0,
            title: "t".into(),
        };
        let spec = spec_of(&build(&inp).unwrap());
        let d = &spec["layers"][0]["data"];
        assert_eq!(spec["layers"][0]["cls"], "ArcLayer");
        assert_eq!(d["n"], 3);
        assert!(
            (d["lon"][0].as_f64().unwrap() - 4.0).abs() < 1e-6
                && (d["lon2"][0].as_f64().unwrap() - 139.0).abs() < 1e-6
        );
        assert_eq!(spec["layers"].as_array().unwrap().len(), 1, "the hidden layer is not exported");
    }

    #[test]
    fn nothing_visible_is_an_error() {
        let mut inp = input(LayerKind::Points, 2);
        inp.layers[0].visible = false;
        assert!(build(&inp).unwrap_err().contains("no visible layer"));
    }

    #[test]
    fn number_writer_trims_and_rounds() {
        let mut s = String::new();
        num(&mut s, 4.0);
        s.push(' ');
        num(&mut s, -0.000_001);
        s.push(' ');
        num(&mut s, 12.345_678_9);
        s.push(' ');
        num(&mut s, f64::NAN);
        s.push(' ');
        num(&mut s, 100.0);
        assert_eq!(s, "4 0 12.34568 null 100");
    }

    #[test]
    fn size_estimate_tracks_the_real_page_and_the_verdicts_follow_the_limits() {
        for (kind, n) in [(LayerKind::Points, 2_000), (LayerKind::Heatmap, 2_000)] {
            let inp = input(kind, n);
            let est = estimate_bytes(&inp) as f64;
            let real = build(&inp).unwrap().len() as f64;
            assert!(est > real * 0.6 && est < real * 1.6, "{kind:?}: estimate {est} real {real}");
        }
        assert_eq!(verdict(1_000_000), Verdict::Ok);
        assert!(matches!(verdict(WARN_BYTES + 1), Verdict::Warn(m) if m.contains("MB")));
        let Verdict::Refuse(m) = verdict(REFUSE_BYTES + 1) else { panic!("refused") };
        assert!(m.contains("200") || m.contains("browser"));
        assert_eq!(mb(83 * 1_048_576), "83 MB");
    }

    #[test]
    fn file_urls_are_percent_encoded() {
        assert_eq!(
            file_url(std::path::Path::new("/home/a b/c\u{e9}.html")),
            "file:///home/a%20b/c%C3%A9.html"
        );
        assert_eq!(file_url(std::path::Path::new("/tmp/theta-map-1.html")), "file:///tmp/theta-map-1.html");
    }

    #[test]
    fn metres_per_pixel_halves_each_zoom_and_shrinks_with_latitude() {
        assert!((metres_per_pixel(0.0, 0.0) * 512.0 - 40_075_016.686).abs() < 0.001);
        let a = metres_per_pixel(5.0, 0.0);
        assert!((metres_per_pixel(6.0, 0.0) * 2.0 - a).abs() < 1e-6);
        assert!(metres_per_pixel(5.0, 60.0) < a * 0.51);
    }

    /// Writes sample pages for the browser check (`THETA_DECK_OUT=dir cargo test ... -- --ignored`).
    #[test]
    #[ignore]
    fn write_sample_pages() {
        let Some(dir) = std::env::var_os("THETA_DECK_OUT") else { return };
        let cities = [
            ("London", -0.12, 51.5),
            ("Paris", 2.35, 48.86),
            ("New York", -74.0, 40.7),
            ("Tokyo", 139.7, 35.7),
            ("Sydney", 151.2, -33.9),
            ("Cairo", 31.2, 30.0),
            ("Mumbai", 72.8, 19.1),
            ("Los Angeles", -118.2, 34.05),
        ];
        let mut feats = Vec::new();
        for (i, (n, lon, lat)) in cities.iter().enumerate() {
            let mut f = point(i, i, 0, *lon, *lat, (i * 10 + 5) as f64);
            f.label = Some((*n).into());
            feats.push(f);
            let mut named = point(i, i, 4, *lon, *lat, 1.0);
            named.label = Some((*n).into());
            feats.push(named);
            // Layer 1 holds the arc origins and layer 3 their destinations (same rows).
            feats.push(point(i, i, 1, *lon, *lat, 1.0));
            let (_, lon2, lat2) = cities[(i + 3) % cities.len()];
            feats.push(point(i, i, 3, lon2, lat2, 1.0));
        }
        // A few hundred scattered points for the aggregation layers.
        for i in 0..400 {
            let (lon, lat) =
                (-10.0 + (i % 20) as f64 * 1.3 + (i / 20) as f64 * 0.1, 40.0 + (i / 20) as f64 * 1.1);
            let mut scatter = point(i, 100 + i, 2, lon, lat, (i % 17) as f64);
            scatter.label = None;
            feats.push(scatter);
        }
        let prepared = Arc::new(prepare(&feats));
        let mk = |name: &str, kind: LayerKind, dest: Option<usize>, only_points: bool| {
            let mut style = LayerStyle::default();
            style.kind = kind;
            style.labels.column = None;
            style.bins.cell_px = 30.0;
            DeckLayerIn {
                name: name.into(),
                visible: true,
                style,
                columns: vec!["w".into(), "kind".into()],
                only_points,
                colors: vec![[78, 121, 167]],
                dest,
            }
        };
        let base = |layers: Vec<DeckLayerIn>, legends: Vec<Legend>, dark: bool| DeckIn {
            class_of: vec![0; prepared.features.len()],
            width_of: vec![2.0; prepared.features.len()],
            radius_of: vec![6.0; prepared.features.len()],
            prepared: prepared.clone(),
            source: Arc::new(feats.clone()),
            layers,
            legends,
            basemap: crate::basemap::builtins().into_iter().find(|b| b.dark == dark).unwrap(),
            view: [20.0, 30.0, 2.0],
            bearing: 0.0,
            pitch: 0.0,
            title: "Theta map".into(),
        };
        let dir = std::path::PathBuf::from(dir);
        let legend = Legend {
            title: "w".into(),
            body: crate::layers::LegendBody::Classes(vec![([78, 121, 167], "0 \u{2013} 50".into())]),
        };
        let hide = |n: &str| DeckLayerIn { visible: false, ..mk(n, LayerKind::Points, None, true) };
        let all = vec![
            mk("cities", LayerKind::Points, None, true),
            mk("arcs", LayerKind::Arcs, Some(3), true),
            hide("scatter"),
            hide("destinations"),
            {
                let mut l = mk("names", LayerKind::Labels, None, true);
                l.style.labels.min_zoom = 2.0;
                l
            },
        ];
        std::fs::write(dir.join("arcs_labels.html"), build(&base(all, vec![legend.clone()], false)).unwrap())
            .unwrap();
        let mut hex = mk("scatter", LayerKind::Hexagons, None, true);
        hex.name = "hex".into();
        let heat = mk("heat", LayerKind::Heatmap, None, true);
        let grid = mk("grid", LayerKind::Grid, None, true);
        for (name, layer, dark) in [("hex_dark", hex, true), ("heat", heat, false), ("grid", grid, false)] {
            // The 400 scattered points are layer 2; the first two layers are hidden.
            let hidden = |n: &str| DeckLayerIn { visible: false, ..mk(n, LayerKind::Points, None, true) };
            let inp = base(vec![hidden("a"), hidden("b"), layer], vec![legend.clone()], dark);
            std::fs::write(dir.join(format!("{name}.html")), build(&inp).unwrap()).unwrap();
        }
    }
}
