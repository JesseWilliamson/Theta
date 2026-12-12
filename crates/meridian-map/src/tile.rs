//! Visit source geometry once on a tile worker. Geometry stays in native MVT
//! coordinates until the host projects it. Strings only live for this tile.
use crate::{Layer, Tags};
#[cfg(any(feature = "icons", feature = "labels"))]
use fast_mvt::MvtCoord;
use fast_mvt::{MvtGeometry, MvtReaderRef, MvtValueRef as V};

pub struct Feature<'a> {
    pub index: usize,
    pub source: &'a str,
    pub layer: Option<Layer>,
    pub extent: u32,
    pub geometry: MvtGeometry,
    #[cfg(any(feature = "icons", feature = "labels"))]
    pub symbol: Option<crate::symbols::Symbol>,
}

fn tag<'a>(t: &mut Tags<'a>, k: &str, v: V<'a>) {
    match (k, v) {
        ("pmap:kind", V::String(s)) => t.kind = s,
        ("kind", V::String(s)) if t.kind.is_empty() => t.kind = s,
        ("kind_detail" | "railway", V::String(s)) => t.detail = s,
        ("is_tunnel", V::Bool(b)) => t.tunnel = b,
        ("name", V::String(s)) => t.local_name = s,
        ("name:en" | "name_en", V::String(s)) => t.english_name = s,
        ("sort_rank" | "rank", V::UInt(r)) => t.rank = Some(r.min(15) as u8),
        _ => {}
    }
}

#[cfg(any(feature = "icons", feature = "labels"))]
fn anchor(g: &MvtGeometry) -> Option<MvtCoord> {
    match g {
        MvtGeometry::Point(p) => Some(p.0),
        MvtGeometry::MultiPoint(ps) => ps.0.first().map(|p| p.0),
        MvtGeometry::LineString(line) => street_anchor(std::iter::once(line)),
        MvtGeometry::MultiLineString(lines) => street_anchor(lines.0.iter()),
        _ => None,
    }
}

// Prefer a long straight segment. No allocation or second copy of road geometry.
#[cfg(any(feature = "icons", feature = "labels"))]
fn street_anchor<'a>(lines: impl Iterator<Item = &'a fast_mvt::MvtLineString>) -> Option<MvtCoord> {
    let [a, b] = *lines.flat_map(|line| line.0.array_windows::<2>()).max_by_key(|[a, b]| {
        let dx = i128::from(a.x) - i128::from(b.x);
        let dy = i128::from(a.y) - i128::from(b.y);
        dx * dx + dy * dy
    })?;
    Some(MvtCoord { x: a.x.midpoint(b.x), y: a.y.midpoint(b.y) })
}

pub fn visit(bytes: &[u8], z: u8, mut emit: impl FnMut(Feature<'_>)) -> Result<(), String> {
    let reader = MvtReaderRef::new(bytes).map_err(|e| e.to_string())?;
    for (index, layer) in reader.layers().enumerate() {
        let extent = layer.extent();
        if extent == 0 {
            return Err("MVT has zero extent".into());
        }
        let source = layer.name();
        for f in layer.features() {
            let mut t = Tags::default();
            for kv in f.properties() {
                let (k, v) = kv.map_err(|e| e.to_string())?;
                tag(&mut t, k, v);
            }
            let geometry = f.geometry().map_err(|e| e.to_string())?;
            #[cfg(any(feature = "icons", feature = "labels"))]
            let symbol = if t.local_name.is_empty() && t.english_name.is_empty() {
                None
            } else {
                anchor(&geometry).and_then(|p| {
                    let pt = [p.x, p.y].map(|c| f64::from(c) / f64::from(extent));
                    if !pt.iter().all(|v| (0.0..1.0).contains(v)) {
                        return None;
                    }
                    crate::symbols::Symbol::new(source, &t, z, pt)
                })
            };
            emit(Feature {
                index,
                source,
                layer: Layer::classify(source, &t, z),
                extent,
                geometry,
                #[cfg(any(feature = "icons", feature = "labels"))]
                symbol,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protomaps_kind_takes_precedence_in_both_tag_orders() {
        for reverse in [false, true] {
            let mut t = Tags::default();
            let mut kv = [("kind", "street"), ("pmap:kind", "major_road")];
            if reverse {
                kv.reverse();
            }
            for (k, v) in kv {
                tag(&mut t, k, V::String(v));
            }
            assert_eq!(Layer::classify("roads", &t, 14), Some(Layer::Main));
            tag(&mut t, "is_tunnel", V::Bool(true));
            assert_eq!(Layer::classify("roads", &t, 14), None);
        }
    }

    #[cfg(any(feature = "icons", feature = "labels"))]
    #[test]
    fn streets_use_the_longest_visible_run() {
        let lines = [
            fast_mvt::MvtLineString::from(vec![(0, 0), (1, 0)]),
            fast_mvt::MvtLineString::from(vec![(1, 2), (21, 2)]),
        ];
        assert_eq!(street_anchor(lines.iter()), Some(MvtCoord { x: 11, y: 2 }));
    }
}
