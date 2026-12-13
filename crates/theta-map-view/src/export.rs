//! Clipboard and export text produced from the panel's state.

use crate::core::Core;
use crate::deckgl::{DeckIn, DeckLayerIn};
use crate::layers::{Legend, LegendBody, default_rgb, heat_legend};
use crate::ramp::PaletteId;
use crate::style::{BinValue, LayerKind};
use crate::world::Mode;
use theta_geo::{Coord, Crs, Feature, guess_crs, to_geojson_feature_collection, to_lon_lat};

/// Pretty-printed FeatureCollection of the visible layers. Coordinates are reprojected to
/// lon/lat whenever the source CRS is known (GeoJSON mandates WGS 84); planar data is
/// exported as it is. Each feature carries the row's other columns as properties, plus its
/// label and, when there are several layers, the layer name.
pub fn geojson(core: &Core) -> String {
    let mut items: Vec<(Feature, serde_json::Map<String, serde_json::Value>)> = Vec::new();
    for f in &core.prepared.features {
        if !core.layer_visible(f) {
            continue;
        }
        let src = &core.source[f.src];
        let crs = guess_crs(src.feature.srid, src.feature.geometry.bbox());
        let geom = match crs {
            Crs::Planar => src.feature.geometry.clone(),
            crs => src.feature.geometry.map_coords(&|c| to_lon_lat(c, crs).unwrap_or(c)),
        };
        let mut props = serde_json::Map::new();
        if let Some(l) = &src.label {
            props.insert("label".into(), l.clone().into());
        }
        for (k, v) in &src.properties {
            props.insert(k.clone(), v.clone().into());
        }
        if core.layers.len() > 1
            && let Some(l) = core.layers.get(f.layer)
        {
            props.insert("layer".into(), l.name.clone().into());
        }
        items.push((Feature::new(geom, Some(4326)), props));
    }
    serde_json::to_string_pretty(&to_geojson_feature_collection(&items)).unwrap_or_default()
}

/// What the deck.gl export is built from, or why there is nothing to export.
pub fn deck_input(core: &Core, title: &str) -> Result<DeckIn, String> {
    if core.is_empty() {
        return Err("There is nothing on the map to export.".into());
    }
    let crate::camera::Camera::Geo(view) = &core.camera else {
        return Err("deck.gl needs geographic data. This result has no known SRID, so it cannot be placed on a world map.".into());
    };
    if core.prepared.mode != Mode::Geographic {
        return Err("deck.gl needs geographic data. This result has no known SRID, so it cannot be placed on a world map.".into());
    }
    let [lon, lat] = view.center();
    let dark = core.ls.dark;
    let mut layers = Vec::new();
    let mut legends: Vec<Legend> = Vec::new();
    for (li, l) in core.layers.iter().enumerate() {
        let st = core.style(li).clone();
        let rt = core.ls.rt.get(li).cloned().unwrap_or_default();
        let colors = if rt.coloring.colors.is_empty() { vec![default_rgb(li, dark)] } else { rt.coloring.colors.clone() };
        let dest = st.arcs.dest.as_ref().and_then(|n| core.layers.iter().position(|o| &o.name == n)).filter(|d| *d != li);
        if l.visible {
            match st.kind {
                LayerKind::Auto | LayerKind::Points | LayerKind::Lines | LayerKind::Arcs => legends.extend(rt.coloring.legend.clone()),
                LayerKind::Heatmap => legends.push(heat_legend(&st.heatmap, st.heatmap.weight.as_deref())),
                LayerKind::Hexagons | LayerKind::Grid => {
                    let b = &st.bins;
                    legends.push(Legend {
                        title: match (b.value, &b.column) {
                            (BinValue::Count, _) | (_, None) => "Count".to_string(),
                            (v, Some(c)) => format!("{} of {c}", v.label()),
                        },
                        body: LegendBody::Gradient {
                            colors: PaletteId::classes(b.palette, 12, b.reversed),
                            low: "Low".into(),
                            high: "High".into(),
                        },
                    });
                }
                LayerKind::Clusters | LayerKind::Labels => {}
            }
        }
        layers.push(DeckLayerIn {
            name: l.name.clone(),
            visible: l.visible,
            style: st,
            columns: l.columns.clone(),
            only_points: rt.only_points,
            colors,
            dest,
        });
    }
    Ok(DeckIn {
        prepared: core.prepared.clone(),
        source: core.source.clone(),
        class_of: core.ls.class_of.clone(),
        width_of: core.ls.width_of.clone(),
        radius_of: core.ls.radius_of.as_ref().clone(),
        layers,
        legends,
        basemap: core.basemap_info.clone(),
        view: [lon, lat, view.z],
        // Meridian rotates the map beneath the camera. MapLibre uses the camera heading.
        bearing: -view.angle.to_degrees(),
        pitch: view.pitch.to_degrees(),
        title: title.to_string(),
    })
}

/// "Copy coordinates" text: `lon, lat` with 6 decimals (about 0.1 m), or the planar pair as is.
pub fn coord_text(c: Coord, geographic: bool) -> String {
    if geographic { format!("{:.6}, {:.6}", c[0], c[1]) } else { format!("{}, {}", c[0], c[1]) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MapFeature, MapLayer};
    use theta_geo::Geometry;

    fn feature(g: Geometry, srid: Option<i32>, layer: usize) -> MapFeature {
        MapFeature {
            feature: Feature::new(g, srid),
            row: 0,
            label: Some("Vienna".into()),
            properties: vec![("country".into(), "AT".into())],
            values: vec![],
            layer,
        }
    }

    fn core() -> Core {
        let mut c = Core::new(String::new());
        c.set_features(
            vec![MapLayer::new("a", vec![]), MapLayer { visible: false, ..MapLayer::new("b", vec![]) }],
            vec![
                feature(Geometry::Point(Some([601_800.0, 5_340_000.0])), Some(32633), 0),
                feature(Geometry::Point(Some([1.0, 2.0])), Some(4326), 1),
            ],
        );
        c
    }

    #[test]
    fn exports_only_visible_layers_reprojected_with_properties() {
        let v: serde_json::Value = serde_json::from_str(&geojson(&core())).unwrap();
        let feats = v["features"].as_array().unwrap();
        assert_eq!(feats.len(), 1, "layer b is hidden");
        let coords = feats[0]["geometry"]["coordinates"].as_array().unwrap();
        assert!((coords[0].as_f64().unwrap() - 16.37).abs() < 0.05, "{coords:?}");
        assert!((coords[1].as_f64().unwrap() - 48.2).abs() < 0.05);
        assert_eq!(feats[0]["properties"]["label"], "Vienna");
        assert_eq!(feats[0]["properties"]["country"], "AT");
        assert_eq!(feats[0]["properties"]["layer"], "a");
        assert_eq!(v["type"], "FeatureCollection");
    }

    #[test]
    fn empty_export_is_a_valid_collection() {
        let c = Core::new(String::new());
        let v: serde_json::Value = serde_json::from_str(&geojson(&c)).unwrap();
        assert_eq!(v["features"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn deck_export_tracks_meridian_camera() {
        let mut c = core();
        let crate::camera::Camera::Geo(view) = &mut c.camera else { panic!("geographic features") };
        view.angle = 45_f64.to_radians();
        view.pitch = 60_f64.to_radians();
        let [lon, lat] = view.center();
        let z = view.z;
        let deck = deck_input(&c, "map").unwrap();
        assert_eq!(deck.view, [lon, lat, z]);
        assert!((deck.bearing + 45.0).abs() < 1e-6);
        assert!((deck.pitch - 60.0).abs() < 1e-6);
    }

    #[test]
    fn coordinate_text() {
        assert_eq!(coord_text([16.373_123_456, 48.2], true), "16.373123, 48.200000");
        assert_eq!(coord_text([12.5, -3.0], false), "12.5, -3");
    }
}
