//! Finding geometry columns in a result and turning rows into map features.

use std::sync::Arc;
use theta_core::{Column, ResultSet, TypeKind, Value};
use theta_geo::{Feature, PointElevation};
use theta_map_view::{GeometryHeight, MapFeature, MapLayer, MapValue};

pub const MAX_PROPERTIES: usize = 12;
const MAX_PROP_CHARS: usize = 120;
/// Text columns are sniffed on this many non-null leading values.
const SNIFF: usize = 5;

pub struct GeoData {
    pub layers: Vec<MapLayer>,
    pub features: Arc<Vec<MapFeature>>,
    /// Result column index of each layer.
    pub columns: Vec<usize>,
}

fn decode(v: &Value) -> Option<(Feature, Option<PointElevation>)> {
    match v {
        Value::Geometry(b) => theta_geo::parse_wkb_with_elevation(b).ok(),
        Value::Text(s) | Value::Unknown(s) | Value::Json(s) => theta_geo::parse_any_text_with_elevation(s),
        _ => None,
    }
}

/// Result column indexes that hold geometry.
pub fn geometry_columns(result: &ResultSet) -> Vec<usize> {
    (0..result.columns.len())
        .filter(|&i| {
            if result.rows.iter().any(|r| matches!(r.get(i), Some(Value::Geometry(_)))) {
                return true;
            }
            let text_like =
                matches!(result.columns[i].kind, TypeKind::Text | TypeKind::Json | TypeKind::Other);
            if !text_like {
                return false;
            }
            let sample: Vec<&Value> =
                result.rows.iter().filter_map(|r| r.get(i)).filter(|v| !v.is_null()).take(SNIFF).collect();
            !sample.is_empty() && sample.iter().all(|v| decode(v).is_some())
        })
        .collect()
}

fn label_column(columns: &[Column], geo: &[usize]) -> Option<usize> {
    let ok = |i: &usize| !geo.contains(i);
    (0..columns.len())
        .filter(ok)
        .find(|&i| {
            columns[i].kind == TypeKind::Text
                && ["name", "title", "label"].contains(&columns[i].name.to_lowercase().as_str())
        })
        .or_else(|| (0..columns.len()).filter(ok).find(|&i| columns[i].kind == TypeKind::Text))
        .or_else(|| (0..columns.len()).find(ok))
}

/// A cell as a typed map value: numbers stay numbers (so layers can colour and size by
/// them), NULL stays NULL, everything else is its display text.
fn typed(v: &Value) -> MapValue {
    match v {
        Value::Null => MapValue::Null,
        Value::Int(i) => MapValue::Num(*i as f64),
        Value::UInt(u) => MapValue::Num(*u as f64),
        Value::Float(f) => MapValue::Num(*f),
        Value::Decimal(d) => {
            d.parse::<f64>().map_or_else(|_| MapValue::Text(cap(d.clone()).into()), MapValue::Num)
        }
        other => MapValue::Text(cap(other.display()).into()),
    }
}

fn cap(s: String) -> String {
    if s.chars().count() > MAX_PROP_CHARS {
        format!("{}…", s.chars().take(MAX_PROP_CHARS).collect::<String>())
    } else {
        s
    }
}

/// Build layers and features; `None` when the result has no geometry.
pub fn extract(result: &ResultSet) -> Option<GeoData> {
    let geo = geometry_columns(result);
    if geo.is_empty() {
        return None;
    }
    let label = label_column(&result.columns, &geo);
    // Typed values cover every non-geometry column (the label column too); the hover card keeps
    // showing the first few as display strings.
    let value_cols: Vec<usize> = (0..result.columns.len()).filter(|i| !geo.contains(i)).collect();
    let names: Vec<String> = value_cols.iter().map(|&i| result.columns[i].name.clone()).collect();
    let mut layers: Vec<MapLayer> =
        geo.iter().map(|&i| MapLayer::new(result.columns[i].name.clone(), names.clone())).collect();
    let prop_cols: Vec<usize> = value_cols.iter().copied().filter(|i| Some(*i) != label).collect();
    let mut features = Vec::new();
    // Most workspaces have no Z. Keep only the sparse hits during extraction, then
    // add aligned columns to affected layers without growing every 2D feature.
    let mut elevation_rows = Vec::new();
    let mut elevation_fields = vec![[false; 2]; layers.len()];
    for (row_idx, row) in result.rows.iter().enumerate() {
        let mut values: Option<Vec<MapValue>> = None;
        for (layer, &col) in geo.iter().enumerate() {
            let Some((feature, elevation)) = row.get(col).and_then(decode) else { continue };
            if let Some(z) = elevation {
                elevation_rows.push((features.len(), z));
                elevation_fields[layer][usize::from(!z.metres)] = true;
            }
            let label = label.and_then(|i| row.get(i)).filter(|v| !v.is_null()).map(|v| cap(v.display()));
            let properties = prop_cols
                .iter()
                .filter_map(|&i| {
                    let v = row.get(i)?;
                    (!v.is_null()).then(|| (result.columns[i].name.clone(), cap(v.display())))
                })
                .take(MAX_PROPERTIES)
                .collect();
            // A one-layer query can build values directly into the feature. For
            // multi-layer rows, reuse typed cells across each decoded geometry.
            let reserve = usize::from(elevation_fields[layer].iter().any(|present| *present)) * 2;
            let values = if geo.len() == 1 {
                let mut own = Vec::with_capacity(value_cols.len() + reserve);
                own.extend(value_cols.iter().map(|&i| row.get(i).map_or(MapValue::Null, typed)));
                own
            } else {
                let shared = values.get_or_insert_with(|| {
                    value_cols.iter().map(|&i| row.get(i).map_or(MapValue::Null, typed)).collect()
                });
                let mut own = Vec::with_capacity(shared.len() + reserve);
                own.extend_from_slice(shared);
                own
            };
            features.push(MapFeature { feature, row: row_idx, label, properties, values, layer });
        }
    }
    if !elevation_rows.is_empty() {
        for (layer, fields) in layers.iter_mut().zip(&elevation_fields) {
            let measured = ("Geometry altitude (m)", GeometryHeight::EllipsoidalMetres);
            let raw = ("Geometry Z (source units)", GeometryHeight::RawZ);
            for (enabled, (name, kind)) in fields.iter().zip([measured, raw]) {
                if *enabled {
                    layer.push_geometry_height(unused_column_name(&layer.columns, name), kind);
                }
            }
        }
        let mut elevations = elevation_rows.into_iter().peekable();
        for (index, feature) in features.iter_mut().enumerate() {
            let z = elevations.next_if(|(row, _)| *row == index).map(|(_, z)| z);
            for (field, enabled) in elevation_fields[feature.layer].iter().enumerate() {
                if *enabled {
                    feature.values.push(
                        z.filter(|v| usize::from(!v.metres) == field)
                            .map_or(MapValue::Null, |v| MapValue::Num(v.value)),
                    );
                }
            }
        }
    }
    (!features.is_empty()).then_some(GeoData { layers, features: Arc::new(features), columns: geo })
}

fn unused_column_name(columns: &[String], base: &str) -> String {
    if !columns.iter().any(|c| c == base) {
        return base.into();
    }
    (2..)
        .map(|n| format!("{base} ({n})"))
        .find(|candidate| !columns.contains(candidate))
        .expect("there are finitely many source columns")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, kind: TypeKind) -> Column {
        Column { name: name.into(), type_name: "t".into(), kind, origin: None }
    }

    fn point_wkb(x: f64, y: f64) -> Vec<u8> {
        let mut b = vec![1u8, 1, 0, 0, 0];
        b.extend(x.to_le_bytes());
        b.extend(y.to_le_bytes());
        b
    }

    #[test]
    fn australian_3d_query_points_keep_source_srid_and_only_promote_ellipsoidal_z() {
        let mut r = ResultSet {
            columns: vec![
                col("label", TypeKind::Text),
                col("geom", TypeKind::Text),
                col("sample_count", TypeKind::Integer),
            ],
            rows: vec![
                vec![
                    Value::Text("NSW datum".into()),
                    Value::Text("SRID=7843;POINT Z (151.78 -32.93 42)".into()),
                    Value::Int(82),
                ],
                vec![
                    Value::Text("WGS 84 datum".into()),
                    Value::Text("SRID=4979;POINT Z (151.80 -32.94 -12)".into()),
                    Value::Int(5),
                ],
                vec![
                    Value::Text("GDA2020 2D".into()),
                    Value::Text("SRID=7844;POINT Z (151.82 -32.95 7)".into()),
                    Value::Int(3),
                ],
                vec![
                    Value::Text("AHD".into()),
                    Value::Text("SRID=9463;POINT Z (151.84 -32.96 9)".into()),
                    Value::Int(1),
                ],
            ],
            truncated: false,
        };
        let g = extract(&r).unwrap();
        assert_eq!(
            g.layers[0].columns,
            ["label", "sample_count", "Geometry altitude (m)", "Geometry Z (source units)"]
        );
        assert_eq!(g.layers[0].geometry_height(1), None);
        assert_eq!(g.layers[0].geometry_height(2), Some(GeometryHeight::EllipsoidalMetres));
        assert_eq!(g.layers[0].geometry_height(3), Some(GeometryHeight::RawZ));
        for (i, (srid, count, height, raw)) in [
            (7843, 82.0, MapValue::Num(42.0), MapValue::Null),
            (4979, 5.0, MapValue::Num(-12.0), MapValue::Null),
            (7844, 3.0, MapValue::Null, MapValue::Num(7.0)),
            (9463, 1.0, MapValue::Null, MapValue::Num(9.0)),
        ]
        .into_iter()
        .enumerate()
        {
            let f = &g.features[i];
            assert_eq!(f.row, i);
            assert_eq!(f.feature.srid, Some(srid));
            assert_eq!(f.values[1..], [MapValue::Num(count), height, raw]);
        }
        r.rows.truncate(1);
        let g = extract(&r).unwrap();
        assert_eq!(g.layers[0].columns, ["label", "sample_count", "Geometry altitude (m)"]);
        assert_eq!(g.features[0].values[2], MapValue::Num(42.0));
    }

    #[test]
    fn wkb_column_becomes_layer() {
        let r = ResultSet {
            columns: vec![
                col("id", TypeKind::Integer),
                col("name", TypeKind::Text),
                col("geom", TypeKind::Other),
            ],
            rows: vec![
                vec![Value::Int(1), Value::Text("A".into()), Value::Geometry(point_wkb(4.9, 52.37))],
                vec![Value::Int(2), Value::Text("B".into()), Value::Null],
            ],
            truncated: false,
        };
        let g = extract(&r).unwrap();
        assert_eq!(g.layers.len(), 1);
        assert_eq!(g.features.len(), 1);
        assert_eq!(g.features[0].label.as_deref(), Some("A"));
        assert_eq!(g.features[0].properties, vec![("id".to_string(), "1".to_string())]);
    }

    #[test]
    fn values_are_typed_and_aligned_with_the_layer_columns() {
        let r = ResultSet {
            columns: vec![
                col("id", TypeKind::Integer),
                col("name", TypeKind::Text),
                col("w", TypeKind::Decimal),
                col("geom", TypeKind::Other),
            ],
            rows: vec![vec![
                Value::Int(7),
                Value::Text("A".into()),
                Value::Decimal("2.5".into()),
                Value::Geometry(point_wkb(4.9, 52.37)),
            ]],
            truncated: false,
        };
        let g = extract(&r).unwrap();
        assert_eq!(g.layers[0].columns, vec!["id", "name", "w"]);
        assert_eq!(
            g.features[0].values,
            vec![MapValue::Num(7.0), MapValue::Text("A".into()), MapValue::Num(2.5)]
        );
    }

    #[test]
    fn wkt_text_is_sniffed_but_plain_text_is_not() {
        let r = ResultSet {
            columns: vec![col("w", TypeKind::Text), col("t", TypeKind::Text)],
            rows: vec![vec![Value::Text("POINT(1 2)".into()), Value::Text("hello".into())]],
            truncated: false,
        };
        assert_eq!(geometry_columns(&r), vec![0]);
    }

    #[test]
    fn no_geometry_gives_none() {
        let r = ResultSet {
            columns: vec![col("a", TypeKind::Integer)],
            rows: vec![vec![Value::Int(1)]],
            truncated: false,
        };
        assert!(extract(&r).is_none());
    }

    #[test]
    fn elevation_is_typed_and_aligned_in_mixed_layers() {
        let r = ResultSet {
            columns: vec![
                col("name", TypeKind::Text),
                col("Geometry altitude (m)", TypeKind::Text),
                col("g1", TypeKind::Text),
                col("g2", TypeKind::Text),
            ],
            rows: vec![
                vec![
                    Value::Text("A".into()),
                    Value::Text("label".into()),
                    Value::Text("SRID=4979;POINT Z (151 -33 -12.5)".into()),
                    Value::Text("POINT (151 -33)".into()),
                ],
                vec![
                    Value::Text("B".into()),
                    Value::Null,
                    Value::Text("POINT Z (149 -35 75)".into()),
                    Value::Text("POINT M (149 -35 1000)".into()),
                ],
                vec![
                    Value::Text("C".into()),
                    Value::Null,
                    Value::Text("POINT (153 -28)".into()),
                    Value::Null,
                ],
            ],
            truncated: false,
        };
        let g = extract(&r).unwrap();
        assert_eq!(
            g.layers[0].columns,
            ["name", "Geometry altitude (m)", "Geometry altitude (m) (2)", "Geometry Z (source units)"],
        );
        assert_eq!(g.layers[1].columns, ["name", "Geometry altitude (m)"]);
        assert_eq!(g.layers[0].geometry_height(1), None);
        assert_eq!(g.layers[0].geometry_height(2), Some(GeometryHeight::EllipsoidalMetres));
        assert_eq!(g.layers[0].geometry_height(3), Some(GeometryHeight::RawZ));
        assert_eq!(g.layers[1].geometry_height(1), None);
        let cloned = g.layers[0].clone();
        assert_eq!(cloned.geometry_height(2), Some(GeometryHeight::EllipsoidalMetres));
        assert_eq!(cloned.geometry_height(3), Some(GeometryHeight::RawZ));
        assert_eq!(&g.features[0].values[2..], &[MapValue::Num(-12.5), MapValue::Null]);
        assert_eq!(&g.features[2].values[2..], &[MapValue::Null, MapValue::Num(75.0)]);
        assert_eq!(&g.features[4].values[2..], &[MapValue::Null, MapValue::Null]);
        assert_eq!(g.features[1].values.len(), 2);
        assert_eq!(g.features[3].values.len(), 2);
    }

    #[test]
    fn long_properties_are_capped() {
        let long = "x".repeat(500);
        assert!(cap(long).chars().count() <= MAX_PROP_CHARS + 1);
    }
}
