//! Native Meridian map engine. Geographic data and interaction use the same
//! camera as the GL tile renderer, including while the globe flattens.
pub const PLANET: &str = "https://d2pwlu8hb8bg19.cloudfront.net/planet.pmtiles";
pub mod archive;
pub mod camera;
mod context;
pub mod engine;
mod globe;
mod gpu;
mod mesh;
pub mod momentum;
mod placement;
mod routes;
pub mod symbols;
#[cfg(feature = "labels")]
mod text;
pub mod transition;

pub use archive::Key;
pub use camera::Camera;

pub fn width_scale(zoom: f64) -> f32 {
    ((zoom - 15.) * 0.65).exp2().clamp(0.21, 14.) as f32
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Theme {
    Default,
    Dark,
}

impl Theme {
    pub fn dark(self) -> bool {
        self == Self::Dark
    }
}
