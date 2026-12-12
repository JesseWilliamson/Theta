//! GPUI host for the standalone Meridian engine. Query geometry stays in world
//! coordinates until the native renderer returns the camera for a completed frame.
//! Unknown coordinate systems use a local Cartesian grid.

mod agg;
mod arc;
pub mod basemap;
mod camera;
mod classify;
mod clip;
mod core;
mod deckgl;
mod export;
mod grid;
mod index;
mod labels;
mod layer_rows;
mod layers;
mod layers_ui;
mod layerstate;
mod layout;
mod lod;
mod measure_tool;
mod model;
mod palette;
mod panel;
#[cfg(test)]
mod perf_tests;
mod projection;
mod props;
mod ramp;
mod scene;
mod scene_extra;
mod scene_layers;
mod style;
mod style_picker;
mod style_preview;
mod tiler;
mod world;

pub use classify::Method as ClassMethod;
pub use deckgl::{
    DECK_SRI, DECK_VERSION, MAPLIBRE_CSS_SRI, MAPLIBRE_JS_SRI, MAPLIBRE_VERSION, file_url, write_deck_page,
};
pub use model::{GeometryHeight, MapEvent, MapFeature, MapLayer, MapValue, RowInfo};
pub use panel::{LayerPerf, MapPanel};
pub use ramp::PaletteId;
pub use style::{
    BinValue, ColorBy, ColorScheme, ColorSpec, LayerKind, LayerStyle, MapDefaults, Simplify, TilingMode,
};
