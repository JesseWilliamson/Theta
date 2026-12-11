//! Finding geometry or latitude/longitude columns and turning result rows into map features.

use std::sync::Arc;
use theta_core::{Column, ResultSet, TypeKind, Value};
use theta_geo::{Crs, Feature, Geometry, crs_for_srid, to_lon_lat};
use theta_map_view::{MapFeature, MapLayer, MapValue};

pub const MAX_PROPERTIES: usize = 12;
const MAX_PROP_CHARS: usize = 120;
/// Text columns are sniffed on this many non-null leading values.
const SNIFF: usize = 5;

pub struct GeoData {
    pub layers: Vec<MapLayer>,
    pub features: Arc<Vec<MapFeature>>,
    pub audit: Option<CoordinateAudit>,
}

fn decode(v: &Value) -> Option<theta_geo::Feature> {
    match v {
        Value::Geometry(b) => theta_geo::parse_wkb(b).ok(),
        Value::Text(s) | Value::Unknown(s) | Value::Json(s) => theta_geo::parse_any_text(s),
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

/// The selected X/Y columns, independent of their names or positions in SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoordinateMapping {
    pub x: usize,
    pub y: usize,
    pub epsg: i32,
}

pub struct CoordinateAudit {
    pub mapping: CoordinateMapping,
    pub plotted: usize,
    pub skipped: usize,
}

impl CoordinateMapping {
    pub fn new(x: usize, y: usize, epsg: &str) -> Result<Self, &'static str> {
        if x == y {
            return Err("Choose a different column for each axis.");
        }
        let epsg = epsg.trim();
        let code = epsg
            .split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("EPSG"))
            .map_or(epsg, |(_, number)| number.trim());
        let epsg = code.parse().map_err(|_| "Enter an EPSG code, e.g. 4326 or EPSG:3857.")?;
        if crs_for_srid(Some(epsg)) == Crs::Planar {
            return Err(
                "That EPSG code is not supported. Choose a geographic, Web Mercator or supported UTM CRS.",
            );
        }
        Ok(Self { x, y, epsg })
    }

    pub fn from_columns(columns: &[Column]) -> Option<Self> {
        let mut lat = None;
        let mut lon = None;
        for (i, column) in columns.iter().enumerate() {
            let name = &column.name;
            let slot = if name.eq_ignore_ascii_case("lat") || name.eq_ignore_ascii_case("latitude") {
                &mut lat
            } else if name.eq_ignore_ascii_case("lon") || name.eq_ignore_ascii_case("longitude") {
                &mut lon
            } else {
                continue;
            };
            // A join can return duplicate names. Never choose a pair by column order.
            if slot.replace(i).is_some() {
                return None;
            }
        }
        Some(Self { x: lon?, y: lat?, epsg: 4326 })
    }

    fn decode(self, row: &[Value]) -> Option<Feature> {
        // Drivers may only know the type of a SQL expression at runtime. Check actual cells.
        let xy = [number(row.get(self.x)?)?, number(row.get(self.y)?)?];
        if !xy.iter().all(|v| v.is_finite()) {
            return None;
        }
        let crs = crs_for_srid(Some(self.epsg));
        match crs {
            Crs::WebMercator => {
                let max = std::f64::consts::PI * 6_378_137.0;
                if xy.iter().any(|v| v.abs() > max) {
                    return None;
                }
            }
            Crs::Utm { .. }
                if !(100_000.0..=900_000.0).contains(&xy[0]) || !(0.0..=10_000_000.0).contains(&xy[1]) =>
            {
                return None;
            }
            _ => {}
        }
        let [lon, lat] = to_lon_lat(xy, crs)?;
        // The square-world bound above is already checked. Its inverse can round a hair past 180°.
        let lon = if crs == Crs::WebMercator { lon.clamp(-180.0, 180.0) } else { lon };
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        // Store WGS 84 coordinates after the sanity check; the audit keeps the source EPSG code.
        Some(Feature::new(Geometry::Point(Some([lon, lat])), Some(4326)))
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Int(n) => Some(*n as f64),
        Value::UInt(n) => Some(*n as f64),
        Value::Float(n) => Some(*n),
        Value::Decimal(n) => n.parse().ok(),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum LayerSource {
    Geometry(usize),
    Coordinates(CoordinateMapping),
}

impl LayerSource {
    fn title(self, columns: &[Column]) -> String {
        match self {
            Self::Geometry(i) => columns[i].name.clone(),
            Self::Coordinates(c) => format!("{} / {}", columns[c.y].name, columns[c.x].name),
        }
    }

    fn decode(self, row: &[Value]) -> Option<Feature> {
        match self {
            Self::Geometry(i) => row.get(i).and_then(decode),
            Self::Coordinates(c) => c.decode(row),
        }
    }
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

/// Build layers and features. Return the coordinate audit even if no row was valid.
pub fn extract(result: &ResultSet, override_mapping: Option<CoordinateMapping>) -> Option<GeoData> {
    let n = result.columns.len();
    let override_mapping = override_mapping.filter(|c| c.x < n && c.y < n && c.x != c.y);
    let geo = if override_mapping.is_some() { Vec::new() } else { geometry_columns(result) };
    let mapping = if geo.is_empty() {
        Some(override_mapping.or_else(|| CoordinateMapping::from_columns(&result.columns))?)
    } else {
        None
    };
    let (sources, label) = if let Some(c) = mapping {
        (vec![LayerSource::Coordinates(c)], label_column(&result.columns, &[c.x, c.y]))
    } else {
        // Keep geometry authoritative. Adding a WGS 84 layer to a planar result would switch
        // the view to geographic mode and make its existing planar geometry disappear.
        (geo.iter().copied().map(LayerSource::Geometry).collect(), label_column(&result.columns, &geo))
    };
    // Typed values cover every non-geometry column (the label column too); the hover card keeps
    // showing the first few as display strings.
    let value_cols: Vec<usize> = (0..result.columns.len()).filter(|i| !geo.contains(i)).collect();
    let names: Vec<String> = value_cols.iter().map(|&i| result.columns[i].name.clone()).collect();
    let layers: Vec<MapLayer> =
        sources.iter().map(|source| MapLayer::new(source.title(&result.columns), names.clone())).collect();
    let prop_cols: Vec<usize> = value_cols.iter().copied().filter(|i| Some(*i) != label).collect();
    let mut features = Vec::new();
    for (row_idx, row) in result.rows.iter().enumerate() {
        let mut values: Option<Vec<MapValue>> = None;
        for (layer, source) in sources.iter().enumerate() {
            let Some(feature) = source.decode(row) else { continue };
            let label = label.and_then(|i| row.get(i)).filter(|v| !v.is_null()).map(|v| cap(v.display()));
            let properties = prop_cols
                .iter()
                .filter_map(|&i| {
                    let v = row.get(i)?;
                    (!v.is_null()).then(|| (result.columns[i].name.clone(), cap(v.display())))
                })
                .take(MAX_PROPERTIES)
                .collect();
            // One row can feed several layers; its typed values are built once.
            let values = values
                .get_or_insert_with(|| {
                    value_cols.iter().map(|&i| row.get(i).map_or(MapValue::Null, typed)).collect()
                })
                .clone();
            features.push(MapFeature { feature, row: row_idx, label, properties, values, layer });
        }
    }
    let audit = mapping.map(|mapping| CoordinateAudit {
        mapping,
        plotted: features.len(),
        skipped: result.rows.len() - features.len(),
    });
    (audit.is_some() || !features.is_empty()).then_some(GeoData {
        layers,
        features: Arc::new(features),
        audit,
    })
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
        let g = extract(&r, None).unwrap();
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
        let g = extract(&r, None).unwrap();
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
        assert!(extract(&r, None).is_none());
    }

    #[test]
    fn coordinate_columns_use_numeric_cells_in_lon_lat_order() {
        let r = ResultSet {
            columns: vec![
                col("LONGITUDE", TypeKind::Other),
                col("Latitude", TypeKind::Other),
                col("name", TypeKind::Text),
            ],
            rows: vec![
                vec![Value::Text("1".into()), Value::Int(0)],
                vec![
                    Value::Decimal("151.7817".into()),
                    Value::Float(-32.9283),
                    Value::Text("Newcastle".into()),
                ],
                vec![Value::UInt(180), Value::Int(-90)],
                vec![Value::Null, Value::Int(0)],
                vec![Value::Int(0), Value::Null],
                vec![Value::Float(f64::NAN), Value::Int(0)],
                vec![Value::Int(0), Value::Float(f64::INFINITY)],
                vec![Value::Int(-181), Value::Int(0)],
                vec![Value::Int(0), Value::Int(91)],
                vec![Value::Int(0)],
            ],
            truncated: false,
        };
        let g = extract(&r, None).unwrap();
        assert_eq!(g.layers[0].name, "Latitude / LONGITUDE");
        assert_eq!(g.layers[0].columns, vec!["LONGITUDE", "Latitude", "name"]);
        assert_eq!(g.features.iter().map(|f| f.row).collect::<Vec<_>>(), vec![1, 2]);
        let f = &g.features[0];
        assert_eq!(f.feature, Feature::new(Geometry::Point(Some([151.7817, -32.9283])), Some(4326)));
        assert_eq!(f.label.as_deref(), Some("Newcastle"));
        assert_eq!(f.properties[0].0, "LONGITUDE");
        assert_eq!(f.values[1], MapValue::Num(-32.9283));
    }

    #[test]
    fn missing_ambiguous_or_non_numeric_pairs_are_not_guessed() {
        for names in [&["x", "y"][..], &["lat", "x"], &["lat", "lon", "longitude"], &["lat", "LAT", "lon"]] {
            let r = ResultSet {
                columns: names.iter().map(|name| col(name, TypeKind::Integer)).collect(),
                rows: vec![vec![Value::Int(1); names.len()]],
                truncated: false,
            };
            assert!(extract(&r, None).is_none(), "unexpectedly mapped {names:?}");
        }
        let r = ResultSet {
            columns: vec![col("lat", TypeKind::Text), col("lon", TypeKind::Text)],
            rows: vec![vec![Value::Text("1".into()), Value::Text("2".into())]],
            truncated: false,
        };
        let audit = extract(&r, None).unwrap().audit.unwrap();
        assert_eq!((audit.plotted, audit.skipped), (0, 1));
    }

    #[test]
    fn pair_does_not_replace_or_switch_existing_planar_geometry() {
        let r = ResultSet {
            columns: vec![
                col("lat", TypeKind::Float),
                col("lon", TypeKind::Float),
                col("shape", TypeKind::Text),
            ],
            rows: vec![vec![
                Value::Float(-32.9283),
                Value::Float(151.7817),
                Value::Text("SRID=9999;POINT(12345 67890)".into()),
            ]],
            truncated: false,
        };
        let g = extract(&r, None).unwrap();
        assert_eq!(g.layers.len(), 1);
        assert_eq!(g.layers[0].name, "shape");
        assert_eq!(g.features[0].feature.srid, Some(9999));
    }

    #[tokio::test]
    async fn sqlite_query_aliases_reach_the_map_extractor() {
        use theta_core::{ConnectionConfig, DatabaseKind, ExecOptions};

        let mut config = ConnectionConfig::new("map_test", "Map test", DatabaseKind::Sqlite);
        config.path = ":memory:".into();
        let connection = theta_drivers::connect(&config).await.unwrap();
        let result = connection
            .execute(
                "SELECT 'Newcastle' AS name, -32.9283 AS lat, 151.7817 AS lon
                 UNION ALL SELECT 'Skipped', NULL, 151.7817",
                &ExecOptions::default(),
            )
            .await
            .unwrap()
            .result
            .unwrap();
        let map = extract(&result, None).unwrap();
        assert_eq!(map.layers[0].name, "lat / lon");
        assert_eq!(map.features.len(), 1);
        assert_eq!(map.features[0].row, 0);
        assert_eq!(map.features[0].label.as_deref(), Some("Newcastle"));
        assert_eq!(map.features[0].feature.geometry, Geometry::Point(Some([151.7817, -32.9283])));
    }

    #[test]
    fn explicit_column_positions_resolve_duplicates_and_swap_axes() {
        let r = ResultSet {
            columns: vec![
                col("lat", TypeKind::Integer),
                col("lat", TypeKind::Integer),
                col("lon", TypeKind::Integer),
            ],
            rows: vec![vec![Value::Int(1), Value::Int(2), Value::Int(3)]],
            truncated: false,
        };
        assert!(extract(&r, None).is_none());
        let c = CoordinateMapping::new(1, 2, "EPSG:4326").unwrap();
        let g = extract(&r, Some(c)).unwrap();
        assert_eq!(g.features[0].feature.geometry, Geometry::Point(Some([2.0, 3.0])));
        assert_eq!(g.audit.unwrap().mapping, c);
        let swapped = CoordinateMapping::new(2, 1, "4326").unwrap();
        let g = extract(&r, Some(swapped)).unwrap();
        assert_eq!(g.features[0].feature.geometry, Geometry::Point(Some([3.0, 2.0])));
        assert!(CoordinateMapping::new(1, 1, "4326").is_err());
        assert!(CoordinateMapping::new(1, 2, "9999").is_err());
    }

    #[test]
    fn projected_values_are_mapped_and_the_input_crs_is_reported() {
        let xy = theta_geo::lon_lat_to_utm([151.78, -32.93], 56, true);
        let r = ResultSet {
            columns: vec![col("easting", TypeKind::Float), col("northing", TypeKind::Float)],
            rows: vec![
                vec![Value::Float(xy[0]), Value::Float(xy[1])],
                vec![Value::Int(10), Value::Int(6_000_000)],
                vec![Value::Int(500_000), Value::Null],
            ],
            truncated: false,
        };
        assert!(extract(&r, None).is_none());
        let c = CoordinateMapping::new(0, 1, "28356").unwrap();
        let map = extract(&r, Some(c)).unwrap();
        let audit = map.audit.unwrap();
        assert_eq!(audit.mapping.epsg, 28356);
        assert_eq!((audit.plotted, audit.skipped), (1, 2));
        let Geometry::Point(Some([lon, lat])) = map.features[0].feature.geometry else {
            panic!("expected a point");
        };
        assert!((lon - 151.78).abs() < 1e-7 && (lat + 32.93).abs() < 1e-7);
    }

    #[test]
    fn web_mercator_keeps_the_world_edge_but_rejects_outliers() {
        let m = CoordinateMapping::new(0, 1, "3857").unwrap();
        let max = 6_378_137.0 * std::f64::consts::PI;
        assert_eq!(
            m.decode(&[Value::Float(max), Value::Int(0)]).unwrap().geometry,
            Geometry::Point(Some([180.0, 0.0]))
        );
        assert!(m.decode(&[Value::Float(max + 1.0), Value::Int(0)]).is_none());
        assert!(m.decode(&[Value::Int(0), Value::Float(-max - 1.0)]).is_none());
    }

    #[test]
    fn long_properties_are_capped() {
        let long = "x".repeat(500);
        assert!(cap(long).chars().count() <= MAX_PROP_CHARS + 1);
    }
}
