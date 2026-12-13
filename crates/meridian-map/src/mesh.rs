use anyhow::{Context, Result, bail, ensure};
use lyon::{math::point, path::Path, tessellation::*};
use prost::Message;
use serde_json::Value as Json;
#[derive(Clone, Message)]
struct Tile {
    #[prost(message, repeated, tag = "3")]
    layers: Vec<Layer>,
}
#[derive(Clone, Message)]
struct Layer {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(message, repeated, tag = "2")]
    features: Vec<Feature>,
    #[prost(string, repeated, tag = "3")]
    keys: Vec<String>,
    #[prost(message, repeated, tag = "4")]
    values: Vec<Value>,
    #[prost(uint32, optional, tag = "5")]
    extent: Option<u32>,
}
#[derive(Clone, Message)]
struct Value {
    #[prost(string, optional, tag = "1")]
    s: Option<String>,
    #[prost(bool, optional, tag = "7")]
    boolean: Option<bool>,
}
#[derive(Clone, Message)]
struct Feature {
    #[prost(uint32, repeated, tag = "2")]
    tags: Vec<u32>,
    #[prost(uint32, tag = "3")]
    kind: u32,
    #[prost(uint32, repeated, tag = "4")]
    geom: Vec<u32>,
}
impl Layer {
    fn name_keys(&self, field: &str, lang: &str) -> [Option<u32>; 3] {
        let lookup = |k: &str| self.keys.iter().position(|v| v == k).map(|n| n as u32);
        if field == "name" && lang != "local" {
            [lookup(&format!("name:{lang}")), lookup(&format!("name_{lang}")), lookup(field)]
        } else {
            [None, None, lookup(field)]
        }
    }
    fn localized<'a>(&'a self, f: &Feature, keys: &[Option<u32>; 3]) -> Option<&'a str> {
        keys.iter().flatten().find_map(|&i| {
            let v = f.tags.as_chunks::<2>().0.iter().find(|p| p[0] == i)?[1];
            self.values.get(v as usize)?.s.as_deref().filter(|s| !s.trim().is_empty())
        })
    }
    #[cfg(test)]
    fn name<'a>(&'a self, f: &Feature, field: &str, lang: &str) -> Option<&'a str> {
        self.localized(f, &self.name_keys(field, lang))
    }
    fn prop<'a>(&'a self, f: &Feature, key: &str) -> Option<&'a str> {
        self.value(f, key)?.s.as_deref()
    }
    fn value<'a>(&'a self, f: &Feature, key: &str) -> Option<&'a Value> {
        let lookup = |field: &str| self.keys.iter().position(|k| k == field);
        let i = lookup(key).or_else(|| match key {
            "pmap:kind" => lookup("kind"),
            "kind" => lookup("pmap:kind"),
            _ => None,
        })? as u32;
        let v = f.tags.as_chunks::<2>().0.iter().find(|t| t[0] == i)?[1];
        self.values.get(v as usize)
    }
}
pub struct Style {
    pub language: String,
    pub bg: Paint,
    rules: Vec<Rule>,
}
// One palette entry per style layer. Tiles carry the layer index, so
// themes and fractional zoom changes never require new tile geometry.
pub type Palette = [[f32; 4]; 32];
pub struct Paint {
    day: [f32; 3],
    overview: [f32; 3],
    night: [f32; 3],
    fade: Option<[f32; 2]>,
}
fn colour(hex: &str) -> Result<[f32; 3]> {
    ensure!(hex.len() == 7 && hex.starts_with('#'), "use #rrggbb colours");
    let [_, r, g, b] = u32::from_str_radix(&hex[1..], 16)?.to_be_bytes();
    Ok([r, g, b].map(|v| f32::from(v) / 255.))
}

impl Paint {
    fn parse(layer: &Json, day: [f32; 3]) -> Result<Self> {
        let night = &layer["meridian-night"];
        let read = |i: usize| night[i].as_str().map(colour).transpose().map(|c| c.unwrap_or(day));
        let fade = if let Some(f) = layer["meridian-fade"].as_array() {
            ensure!(f.len() == 2, "expected a zoom interval");
            let lo = f[0].as_f64().context("fade start")? as f32;
            let hi = f[1].as_f64().context("fade end")? as f32;
            ensure!(lo >= 6. && hi > lo, "fades must follow the cached globe levels");
            Some([lo, hi])
        } else {
            None
        };
        Ok(Self { day, overview: read(0)?, night: read(1)?, fade })
    }
    pub fn at(&self, z: f32, dark: bool) -> [f32; 4] {
        let smooth = |[lo, hi]: [f32; 2]| {
            let t = ((z - lo) / (hi - lo)).clamp(0., 1.);
            t * t * (3. - 2. * t)
        };
        let t = smooth([6., 10.]);
        let [r, g, b] = if dark {
            std::array::from_fn(|i| self.overview[i] + t * (self.night[i] - self.overview[i]))
        } else {
            self.day
        };
        [r, g, b, self.fade.map_or(1., smooth)]
    }
}
struct Rule {
    paint: Paint,
    screen: Option<crate::routes::Kind>,
    dash: Option<[f32; 2]>,
    road: bool,
    source: String,
    kind: u32,
    color: u32,
    width: f32,
    min: f64,
    max: f64,
    filter: Option<Vec<Json>>,
    field: String,
}
impl Style {
    pub fn palette(&self, z: f32, dark: bool) -> Palette {
        let mut p = [[0.; 4]; 32];
        for (color, rule) in p.iter_mut().zip(&self.rules) {
            *color = rule.paint.at(z, dark);
        }
        p
    }

    pub fn parse(s: &str) -> Result<Self> {
        let j: Json = serde_json::from_str(s)?;
        ensure!(j["version"] == 8);
        let mut out = Self { language: "en".into(), bg: Paint::parse(&Json::Null, [1.; 3])?, rules: vec![] };
        for r in j["layers"].as_array().context("layers")? {
            if r["layout"]["visibility"] == "none" {
                continue;
            }
            let typ = r["type"].as_str().context("type")?;
            let paint = &r["paint"];
            let hex = paint[format!("{typ}-color")].as_str().unwrap_or("#202020");
            let ink = Paint::parse(r, colour(hex)?)?;
            let kind = match typ {
                "background" => {
                    out.bg = ink;
                    continue;
                }
                "symbol" => 1,
                "line" => 2,
                "fill" => 3,
                _ => bail!("unsupported layer {typ}"),
            };
            let filter = r["filter"].as_array().cloned();
            if let Some(f) = &filter {
                ensure!(
                    f.len() >= 3 && matches!(f[0].as_str(), Some("in" | "==")) && f[1].is_string(),
                    "expected legacy string filter"
                )
            }
            let dash = paint
                .get("line-dasharray")
                .map(|v| -> Result<_> {
                    let part = |i: usize| {
                        v[i].as_f64().filter(|&d| (0.1..=512.).contains(&d)).context("dash length")
                    };
                    let w = paint["line-width"].as_f64().unwrap_or(1.).max(0.25);
                    Ok([(part(0)? * w) as f32, (part(1)? * w) as f32])
                })
                .transpose()?;
            ensure!(out.rules.len() < 32, "too many style layers");
            out.rules.push(Rule {
                paint: ink,
                screen: if kind != 2 {
                    None
                } else {
                    match r["meridian-screen-line"].as_str() {
                        Some("track") => Some(crate::routes::Kind::Track),
                        Some("path") => Some(crate::routes::Kind::Path),
                        _ if dash.is_some() && r["meridian-screen-dash"] == true => {
                            Some(crate::routes::Kind::Dash)
                        }
                        _ => None,
                    }
                },
                dash,
                road: typ == "symbol" && r["layout"]["symbol-placement"] == "line",
                kind,
                source: r["source-layer"].as_str().context("source-layer")?.into(),
                color: out.rules.len() as u32,
                width: paint["line-width"].as_f64().unwrap_or(1.) as f32,
                min: r["minzoom"].as_f64().unwrap_or(0.),
                max: r["maxzoom"].as_f64().unwrap_or(31.),
                filter,
                field: r["layout"]["text-field"].as_str().unwrap_or("{name}").trim_matches(['{', '}']).into(),
            });
        }
        Ok(out)
    }
}
// Keep stroke displacements separate from the centreline, so drawing a
// different source level preserves the same width at a given camera zoom.
pub type Buffers = VertexBuffers<[u32; 5], u32>;
pub use crate::width_scale;
pub fn stroke_factor(zoom: f64, level: u8, scale: f32) -> f32 {
    width_scale(zoom) / (width_scale(level as f64) * scale)
}
#[test]
fn continuous_width() {
    for level in 7..=15 {
        for z in [level as f64 - 0.001, level as f64, level as f64 + 0.001] {
            for source in [level - 1, level] {
                let scale = (z - source as f64).exp2() as f32;
                let pixels = scale * width_scale(source as f64) * stroke_factor(z, source, scale);
                assert!((pixels - width_scale(z)).abs() < 1e-5);
            }
        }
    }
}
#[derive(Default)]
pub struct Mesh {
    pub routes: Vec<crate::routes::Route>,
    pub roads: Vec<(Vec<[f32; 2]>, String, u8)>,
    pub buf: Buffers,
    pub labels: Vec<([f32; 2], String, u8)>,
}
fn path(g: &[u32], scale: f32) -> Result<Path> {
    let mut builder = Path::builder();
    let (mut x, mut y) = (0i32, 0i32);
    let mut open = false;
    let mut it = g.iter().copied();
    let delta = |v: u32| ((v >> 1) as i32) ^ -((v & 1) as i32);
    while let Some(cmd) = it.next() {
        let op = cmd & 7;
        let n = cmd >> 3;
        ensure!(n > 0);
        if op == 7 {
            ensure!(open && n == 1);
            builder.end(true);
            open = false;
            continue;
        }
        ensure!(matches!(op, 1 | 2) && n as usize <= it.len() / 2);
        for _ in 0..n {
            x = x.checked_add(delta(it.next().unwrap())).context("x")?;
            y = y.checked_add(delta(it.next().unwrap())).context("y")?;
            let p = point(x as f32 * scale, y as f32 * scale);
            if op == 1 {
                if open {
                    builder.end(false)
                }
                builder.begin(p);
                open = true
            } else {
                ensure!(open);
                builder.line_to(p);
            }
        }
    }
    if open {
        builder.end(false)
    }
    Ok(builder.build())
}
pub fn build(bytes: &[u8], style: &Style, z: u8) -> Result<Mesh> {
    let tile = Tile::decode(bytes)?;
    let mut m = Mesh::default();
    let mut fill = FillTessellator::new();
    let mut stroke = StrokeTessellator::new();
    let width = width_scale(z as f64);
    for r in &style.rules {
        if r.kind == 1 && !cfg!(feature = "labels") && (!cfg!(feature = "icons") || r.source != "pois") {
            continue;
        }
        if (z as f64) < r.min || z as f64 >= r.max {
            continue;
        }
        let Some(l) = tile.layers.iter().find(|l| l.name == r.source) else {
            continue;
        };
        let extent = l.extent.unwrap_or(4096);
        ensure!(extent > 0);
        let scale = 512. / extent as f32;
        let pack = |p: lyon::math::Point| [p.x.to_bits(), p.y.to_bits(), r.color, 0, 0];
        let name_keys = l.name_keys(&r.field, &style.language);
        for f in &l.features {
            if f.kind != if r.road { 2 } else { r.kind } {
                continue;
            }
            // Underground roads must not cover the harbour or surface parks.
            if l.name == "roads" && l.value(f, "is_tunnel").and_then(|v| v.boolean) == Some(true) {
                continue;
            }
            if let Some(filter) = &r.filter {
                let Some(v) = l.prop(f, filter[1].as_str().unwrap()) else {
                    continue;
                };
                if !filter[2..].iter().any(|s| s == v) {
                    continue;
                }
            }
            // Railway facilities share the rail class with the tracks inside them.
            if r.screen == Some(crate::routes::Kind::Track)
                && matches!(
                    l.prop(f, "kind_detail").or_else(|| l.prop(f, "railway")),
                    Some(
                        "station"
                            | "yard"
                            | "platform"
                            | "platform_edge"
                            | "halt"
                            | "tram_stop"
                            | "stop_position"
                    )
                )
            {
                continue;
            }
            if let Some(kind) = r.screen
                && z >= 6
            {
                use lyon::path::Event;
                let kind = if kind == crate::routes::Kind::Path
                    && l.name == "roads"
                    && l.prop(f, "kind_detail") == Some("crossing")
                    && l.prop(f, "pmap:kind") == Some("path")
                {
                    crate::routes::Kind::Crossing
                } else {
                    kind
                };
                let mut points = Vec::new();
                for e in path(&f.geom, scale)?.iter() {
                    match e {
                        Event::Begin { at } => points.push([at.x, at.y]),
                        Event::Line { to, .. } => points.push([to.x, to.y]),
                        Event::End { .. } => {
                            if points.len() >= 2 {
                                m.routes.push(crate::routes::Route {
                                    points: std::mem::take(&mut points),
                                    width: r.width,
                                    kind,
                                    dash: r.dash.unwrap_or([1., 1.]),
                                    color: r.color,
                                });
                            }
                            points.clear();
                        }
                        _ => {}
                    }
                }
                continue;
            }
            if r.road {
                if l.prop(f, "kind") == Some("ferry") {
                    continue;
                }
                if let Some(name) =
                    l.localized(f, &name_keys).filter(|s| !s.is_empty() && s.chars().take(56).count() < 56)
                {
                    let line = path(&f.geom, scale)?;
                    let mut points = vec![];
                    for e in line.iter() {
                        use lyon::path::Event;
                        match e {
                            Event::Begin { at } => points.push([at.x, at.y]),
                            Event::Line { to, .. } => points.push([to.x, to.y]),
                            Event::End { .. } => {
                                if points.len() > 1 {
                                    m.roads.push((std::mem::take(&mut points), name.into(), 9))
                                } else {
                                    points.clear()
                                }
                            }
                            _ => (),
                        }
                    }
                }
                continue;
            }
            if r.kind == 1 {
                if let Some(s) =
                    l.localized(f, &name_keys).filter(|s| !s.is_empty() && s.chars().take(80).count() < 80)
                    && let [9, x, y, ..] = f.geom[..]
                {
                    let p = [x, y].map(|v| (((v >> 1) as i32) ^ -((v & 1) as i32)) as f32 * scale);
                    if p.iter().all(|v| (0.0..512.).contains(v)) {
                        let icon = if l.name != "pois" {
                            0
                        } else {
                            let Some(icon) = crate::symbols::poi_icon(l.prop(f, "kind").unwrap_or("")) else {
                                continue;
                            };
                            icon
                        };
                        m.labels.push((p, s.into(), icon))
                    }
                }
                continue;
            }
            if r.kind == 3 && simple_ring(&f.geom, scale, r.color, &mut m.buf) {
                continue;
            }
            let mut p = path(&f.geom, scale)?;
            if let Some(dash) = r.dash {
                p = dashed(&p, dash.map(|d| d * width))
            }
            if r.kind == 3 {
                fill.tessellate_path(
                    &p,
                    &FillOptions::default(),
                    &mut BuffersBuilder::new(&mut m.buf, |v: FillVertex| pack(v.position())),
                )
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            } else {
                stroke
                    .tessellate_path(
                        &p,
                        &StrokeOptions::default().with_line_width(r.width * width),
                        &mut BuffersBuilder::new(&mut m.buf, |v: StrokeVertex| {
                            let d = v.position() - v.position_on_path();
                            let mut a = pack(v.position());
                            a[3] = d.x.to_bits();
                            a[4] = d.y.to_bits();
                            a
                        }),
                    )
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            }
        }
    }
    Ok(m)
}
#[test]
fn bad_commands() {
    for g in [&[9, 0][..], &[10, 0, 0], &[15], &[0xffffffff]] {
        assert!(path(g, 1.).is_err());
    }
}
// Single-ring convex building footprints need only a triangle fan.
// Require consistent turns and total winding of one revolution.
fn simple_ring(g: &[u32], scale: f32, color: u32, out: &mut Buffers) -> bool {
    if g.len() < 9 || g.len() > 35 || g.len() % 2 != 1 || g[0] != 9 || g[3] & 7 != 2 || g.last() != Some(&15)
    {
        return false;
    }
    let n = (g.len() - 3) / 2;
    if (g[3] >> 3) as usize + 1 != n {
        return false;
    }
    let mut points = [[0i32; 2]; 16];
    let mut p = [0i32; 2];
    for (i, v) in points[..n].iter_mut().enumerate() {
        let start = if i == 0 { 1 } else { 2 * i + 2 };
        for j in 0..2 {
            let a = g[start + j];
            if a > 1 << 20 {
                return false;
            }
            p[j] += ((a >> 1) as i32) ^ -((a & 1) as i32);
        }
        *v = p;
    }
    let mut sign = 0;
    for i in 0..n {
        let [x, y] = points[i];
        let [u, v] = points[(i + 1) % n];
        for (j, &[a, b]) in points[..n].iter().enumerate() {
            if j == i || j == (i + 1) % n {
                continue;
            }
            let cross = (u - x) as i64 * (b - y) as i64 - (v - y) as i64 * (a - x) as i64;
            if cross == 0 {
                return false;
            }
            if sign == 0 {
                sign = cross.signum()
            } else if sign != cross.signum() {
                return false;
            }
        }
    }
    let base = out.vertices.len() as u32;
    for &[x, y] in &points[..n] {
        out.vertices.push([(x as f32 * scale).to_bits(), (y as f32 * scale).to_bits(), color, 0, 0])
    }
    for i in 2..n as u32 {
        out.indices.extend_from_slice(&[base, base + i - 1, base + i])
    }
    true
}
#[test]
fn convex_only() {
    let mut b = Buffers::default();
    assert!(simple_ring(&[9, 0, 0, 26, 8, 0, 0, 8, 7, 0, 15], 1., 0, &mut b));
    assert_eq!(b.indices.len(), 6);
    assert!(!simple_ring(&[9, 0, 0, 26, 8, 8, 7, 0, 8, 7, 15], 1., 0, &mut b));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detail_fades_follow_display_zoom_and_keep_the_globe_palette_stable() {
        let style = Style::parse(include_str!("../assets/style.json")).unwrap();
        for dark in [false, true] {
            assert_eq!(style.palette(2., dark), style.palette(6., dark));
            let buildings = style.rules.iter().find(|r| r.source == "buildings").unwrap();
            let alpha = |z| buildings.paint.at(z, dark)[3];
            assert_eq!(alpha(13.), 0.);
            assert!(alpha(14.) > 0. && alpha(14.) < alpha(15.));
            assert_eq!(alpha(16.), 1.);
            let water = style.rules.iter().find(|r| r.source == "water").unwrap();
            assert_eq!(style.bg.at(17., dark), water.paint.at(17., dark));
        }
        let land = style.rules.iter().find(|r| r.source == "earth").unwrap();
        assert_eq!(land.paint.at(3., false), land.paint.at(16., false));
        assert!(land.paint.at(3., true)[0] > land.paint.at(16., true)[0]);
    }

    #[test]
    fn only_crossings_get_zebra_markings() {
        use crate::routes::Kind;
        let style = Style::parse(include_str!("../assets/style.json")).unwrap();
        let tile = Tile {
            layers: vec![Layer {
                name: "roads".into(),
                extent: Some(512),
                keys: vec!["kind".into(), "kind_detail".into()],
                values: ["path", "footway", "cycleway", "crossing"]
                    .map(|v| Value { s: Some(v.into()), ..Default::default() })
                    .into(),
                features: (1..=3)
                    .map(|i| Feature { kind: 2, tags: vec![0, 0, 1, i], geom: vec![9, 2 * i, 0, 10, 0, 400] })
                    .collect(),
            }],
        }
        .encode_to_vec();
        let m = build(&tile, &style, 15).unwrap();
        assert!(m.routes.iter().map(|r| r.kind).eq([Kind::Path, Kind::Path, Kind::Crossing]));
    }
    #[test]
    fn yard_and_station_boundaries_do_not_get_tracks() {
        let style = Style::parse(include_str!("../assets/style.json")).unwrap();
        let tile = Tile {
            layers: vec![Layer {
                name: "roads".into(),
                extent: Some(512),
                keys: vec!["kind".into(), "kind_detail".into()],
                values: ["rail", "station", "platform", "light_rail", "tram", "yard"]
                    .map(|v| Value { s: Some(v.into()), ..Default::default() })
                    .into(),
                features: (0..=5)
                    .map(|i| Feature { kind: 2, tags: vec![0, 0, 1, i], geom: vec![9, 2 * i, 0, 10, 0, 400] })
                    .collect(),
            }],
        }
        .encode_to_vec();
        let m = build(&tile, &style, 15).unwrap();
        assert_eq!(m.routes.iter().map(|r| r.points[0][0]).collect::<Vec<_>>(), [0., 3., 4.]);
    }
    #[test]
    fn flat_footprints() {
        let style = Style::parse(include_str!("../assets/style.json")).unwrap();
        let tile = Tile {
            layers: vec![Layer {
                name: "buildings".into(),
                extent: Some(512),
                features: vec![Feature {
                    kind: 3,
                    geom: vec![9, 0, 0, 26, 400, 0, 0, 400, 399, 0, 15],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
        .encode_to_vec();
        let m = build(&tile, &style, 15).unwrap();
        assert_eq!(m.buf.indices.len(), 6);
        assert!(m.buf.vertices.iter().all(|v| v[3..] == [0, 0]));
    }
}

#[test]
fn english_first() {
    let l = Layer {
        keys: vec!["name".into(), "name:en".into()],
        values: ["東京", "Tokyo"].map(|s| Value { s: Some(s.into()), ..Default::default() }).to_vec(),
        ..Default::default()
    };
    let f = Feature { tags: vec![0, 0, 1, 1], ..Default::default() };
    assert_eq!(l.name(&f, "name", "en"), Some("Tokyo"));
    for language in ["local", "de"] {
        assert_eq!(l.name(&f, "name", language), Some("東京"))
    }
}

// Maintain dash phase across polyline vertices.
fn dashed(path: &Path, pattern: [f32; 2]) -> Path {
    use lyon::path::Event;
    let mut out = Path::builder();
    let (mut part, mut remaining) = (0, pattern[0]);
    for e in path.iter() {
        match e {
            Event::Begin { .. } => {
                part = 0;
                remaining = pattern[0];
            }
            Event::Line { from, to } => {
                let delta = to - from;
                let length = delta.length();
                if !(1e-5..=4096.).contains(&length) {
                    continue;
                }
                let mut d = 0.;
                while d < length {
                    let end = (d + remaining).min(length);
                    if part == 0 && end > d {
                        out.begin(from + delta * (d / length));
                        out.line_to(from + delta * (end / length));
                        out.end(false);
                    }
                    remaining -= end - d;
                    if remaining < 0.001 || end <= d {
                        part = 1 - part;
                        remaining = pattern[part];
                    }
                    d = end;
                }
            }
            _ => {}
        }
    }
    out.build()
}

#[test]
fn ferry_phase() {
    let mut p = Path::builder();
    p.begin(point(0., 0.));
    p.line_to(point(2., 0.));
    p.line_to(point(10., 0.));
    p.end(false);
    let mut length = 0.;
    for e in dashed(&p.build(), [3., 2.]).iter() {
        if let lyon::path::Event::Line { from, to } = e {
            length += (to - from).length()
        }
    }
    assert_eq!(length, 6.);
}
