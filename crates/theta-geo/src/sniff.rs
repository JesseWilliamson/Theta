//! Cheap detection of geometry in arbitrary text cells.

use crate::error::GeoError;
use crate::geojson::parse_geojson_with_elevation;
use crate::geometry::{Feature, Geometry, PointElevation};
use crate::wkb::parse_hex_wkb_with_elevation;
use crate::wkt::parse_wkt_with_elevation;

const KEYWORDS: [&str; 7] =
    ["POINT", "LINESTRING", "POLYGON", "MULTIPOINT", "MULTILINESTRING", "MULTIPOLYGON", "GEOMETRYCOLLECTION"];

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes().get(..prefix.len()).is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// Decide whether a text cell holds a geometry and decode it.
///
/// Recognises EWKT/WKT, hex (E)WKB and GeoJSON. Result grids call this on every text
/// cell of a column, so each format is gated on a prefix check (`SRID=` or a WKT keyword,
/// a `00`/`01` byte-order pair, a `{`) and ordinary strings are rejected without parsing.
/// A GeoJSON FeatureCollection with several features becomes one `GeometryCollection`.
pub fn parse_any_text(text: &str) -> Option<Feature> {
    parse_any_text_with_elevation(text).map(|(feature, _)| feature)
}

/// Like [`parse_any_text`], also returning a single point's Z when present.
pub fn parse_any_text_with_elevation(text: &str) -> Option<(Feature, Option<PointElevation>)> {
    let t = text.trim();
    let first = *t.as_bytes().first()?;
    match first {
        b'{' => {
            if !t.contains("\"type\"") {
                return None;
            }
            let mut features = parse_geojson_with_elevation(t).ok()?;
            match features.len() {
                0 => None,
                1 => features.pop(),
                _ => {
                    let srid = features[0].0.srid;
                    let parts = features.into_iter().map(|(f, _)| f.geometry).collect();
                    Some((Feature { geometry: Geometry::GeometryCollection(parts), srid }, None))
                }
            }
        }
        b'0' | b'\\' => {
            let digits = t.strip_prefix("\\x").or_else(|| t.strip_prefix("0x")).unwrap_or(t);
            let plausible = digits.len() >= 18 && (digits.starts_with("00") || digits.starts_with("01"));
            if plausible { parse_hex_wkb_with_elevation(t).ok() } else { None }
        }
        _ => {
            if starts_with_ci(t, "SRID=") || KEYWORDS.iter().any(|k| starts_with_ci(t, k)) {
                parse_wkt_with_elevation(t).ok()
            } else {
                None
            }
        }
    }
}

/// Like [`parse_any_text`] but explains the failure; used by the inspector.
pub fn parse_any_text_result(text: &str) -> Result<Feature, GeoError> {
    parse_any_text(text)
        .ok_or_else(|| GeoError::InvalidWkt { offset: 0, message: "not a recognised geometry".into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_each_format() {
        assert!(parse_any_text("POINT(1 2)").is_some());
        assert!(parse_any_text("  srid=4326;point(1 2)").is_some());
        assert!(parse_any_text("0101000020E6100000000000000000F03F0000000000000040").is_some());
        assert!(parse_any_text("\\x0101000000000000000000F03F0000000000000040").is_some());
        assert!(parse_any_text(r#"{"type":"Point","coordinates":[1,2]}"#).is_some());
        assert!(
            parse_any_text(r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]}}"#).is_some()
        );
    }

    #[test]
    fn rejects_ordinary_text() {
        for s in [
            "",
            "   ",
            "hello",
            "Point of sale",
            "polygonal",
            "0123456789",
            "0",
            "00",
            "01abc",
            "{}",
            "{\"a\":1}",
            "{\"type\":\"Nope\"}",
            "123",
            "SRID=abc",
            "POINT",
            "é",
            "0101zz",
            "\\x",
        ] {
            assert!(parse_any_text(s).is_none(), "{s:?}");
        }
    }

    #[test]
    fn feature_collection_merges() {
        let s = r#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]}},{"type":"Feature","geometry":{"type":"Point","coordinates":[3,4]}}]}"#;
        let f = parse_any_text(s).unwrap();
        assert!(matches!(f.geometry, Geometry::GeometryCollection(g) if g.len() == 2));
        assert!(parse_any_text(r#"{"type":"FeatureCollection","features":[]}"#).is_none());
    }

    #[test]
    fn result_variant() {
        assert!(parse_any_text_result("POINT(1 2)").is_ok());
        assert!(parse_any_text_result("nope").is_err());
    }
}

#[cfg(test)]
mod elevations {
    use super::*;
    use crate::parse_wkb_with_elevation;

    fn point_wkb(le: bool, ty: u32, srid: Option<u32>, values: &[f64]) -> Vec<u8> {
        let mut b = vec![u8::from(le)];
        let num = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        b.extend(num(ty));
        if let Some(srid) = srid {
            b.extend(num(srid));
        }
        for v in values {
            b.extend(if le { v.to_le_bytes() } else { v.to_be_bytes() });
        }
        b
    }

    #[test]
    fn wkb_respects_dimensions_endianness_and_units() {
        for le in [true, false] {
            for (ty, srid, tail, expected) in [
                (1001, None, &[31.0][..], Some(PointElevation { value: 31.0, metres: false })),
                (2001, None, &[31.0][..], None),
                (3001, None, &[-31.0, 99.0][..], Some(PointElevation { value: -31.0, metres: false })),
                (
                    0xe000_0001,
                    Some(4979),
                    &[31.0, 99.0][..],
                    Some(PointElevation { value: 31.0, metres: true }),
                ),
                (0xa000_0001, Some(7843), &[42.0][..], Some(PointElevation { value: 42.0, metres: true })),
                (0xa000_0001, Some(7844), &[42.0][..], Some(PointElevation { value: 42.0, metres: false })),
                (0xa000_0001, Some(9463), &[42.0][..], Some(PointElevation { value: 42.0, metres: false })),
            ] {
                let mut xy = vec![151.0, -33.0];
                xy.extend(tail);
                let bytes = point_wkb(le, ty, srid, &xy);
                let (feature, height) = parse_wkb_with_elevation(&bytes).unwrap();
                assert_eq!(feature.geometry, Geometry::Point(Some([151.0, -33.0])));
                assert_eq!(feature.srid, srid.map(|n| n as i32));
                assert_eq!(height, expected);
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                assert_eq!(parse_any_text_with_elevation(&hex).unwrap(), (feature, height));
                assert!(parse_wkb_with_elevation(&bytes[..bytes.len() - 1]).is_err());
            }
        }
    }

    #[test]
    fn wkt_never_reads_an_m_or_malformed_dimensions_as_height() {
        for (s, height) in [
            ("SRID=4979; POINT Z (151 -33 -78.25)", Some((-78.25, true))),
            ("POINTzm (151 -33 10 99)", Some((10.0, false))),
            ("POINT(151 -33 10)", Some((10.0, false))),
            ("POINT M (151 -33 99)", None),
            ("POINTM (151 -33 99)", None),
            ("POINTM Z (151 -33 99)", None),
            ("POINT Z (151 -33 99 100)", None),
            ("POINT ZM (151 -33 99)", None),
            ("POINT Z EMPTY", None),
            ("POINT Z (NaN -33 99)", None),
            ("POINT Z (151 -33 NaN)", None),
            ("LINESTRING Z (1 2 3,4 5 6)", None),
            ("GEOMETRYCOLLECTION (POINT Z (1 2 3))", None),
        ] {
            let got = parse_any_text_with_elevation(s).unwrap().1;
            assert_eq!(got, height.map(|(value, metres)| PointElevation { value, metres }), "{s}");
        }
    }

    #[test]
    fn australian_crs_tags_are_preserved_for_text_geometries() {
        for (srid, metres) in [(7843, true), (7844, false), (9463, false)] {
            for s in [
                format!("SRID={srid}; POINT Z (151.78 -32.93 -42)"),
                format!(
                    r#"{{"type":"Point","coordinates":[151.78,-32.93,-42],"crs":{{"properties":{{"name":"EPSG:{srid}"}}}}}}"#,
                ),
            ] {
                let (feature, z) = parse_any_text_with_elevation(&s).unwrap();
                assert_eq!(feature.srid, Some(srid));
                assert_eq!(feature.geometry, Geometry::Point(Some([151.78, -32.93])));
                assert_eq!(z, Some(PointElevation { value: -42.0, metres }));
            }
        }
    }

    #[test]
    fn standard_geojson_third_coordinate_is_in_metres_but_legacy_crs_is_not_inferred() {
        for (s, height) in [
            (r#"{"type":"Point","coordinates":[151,-33,42]}"#, Some((42.0, true))),
            (
                r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[151,-33,-12]}}"#,
                Some((-12.0, true)),
            ),
            (
                r#"{"type":"Point","coordinates":[151,-33,12],"crs":{"properties":{"name":"EPSG:3857"}}}"#,
                Some((12.0, false)),
            ),
            (r#"{"type":"Point","coordinates":[151,-33]}"#, None),
            (r#"{"type":"Point","coordinates":[151,-33,null]}"#, None),
        ] {
            let got = parse_any_text_with_elevation(s).unwrap().1;
            assert_eq!(got, height.map(|(value, metres)| PointElevation { value, metres }), "{s}");
        }
    }
}
