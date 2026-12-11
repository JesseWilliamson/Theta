//! Credentialed raster basemaps. Credentials are never part of the selected style,
//! persisted settings, disk cache paths, or map exports.
use serde::Deserialize;
use std::{
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use theta_geo::TileId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Provider {
    GoogleRoadmap,
    GoogleSatellite,
    MapboxStreets,
    MapboxSatellite,
    MapboxDark,
    MapboxLight,
}

impl Provider {
    pub(crate) const ALL: [Self; 6] = [
        Self::GoogleRoadmap,
        Self::GoogleSatellite,
        Self::MapboxStreets,
        Self::MapboxSatellite,
        Self::MapboxDark,
        Self::MapboxLight,
    ];

    // Internal tile-source identifiers, deliberately not user-supplied URL templates.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::GoogleRoadmap => "google-roadmap",
            Self::GoogleSatellite => "google-satellite",
            Self::MapboxStreets => "mapbox-streets",
            Self::MapboxSatellite => "mapbox-satellite",
            Self::MapboxDark => "mapbox-dark",
            Self::MapboxLight => "mapbox-light",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::GoogleRoadmap => "Google Maps Roadmap",
            Self::GoogleSatellite => "Google Maps Satellite",
            Self::MapboxStreets => "Mapbox Streets",
            Self::MapboxSatellite => "Mapbox Satellite",
            Self::MapboxDark => "Mapbox Dark",
            Self::MapboxLight => "Mapbox Light (muted)",
        }
    }

    pub(crate) fn google(self) -> bool {
        matches!(self, Self::GoogleRoadmap | Self::GoogleSatellite)
    }

    pub(crate) fn env(self) -> &'static str {
        if self.google() { "THETA_GOOGLE_MAPS_API_KEY" } else { "THETA_MAPBOX_ACCESS_TOKEN" }
    }

    pub(crate) fn template(self) -> String {
        format!("theta-provider:{}", self.id())
    }

    pub(crate) fn parse(template: &str) -> Option<Self> {
        let id = template.strip_prefix("theta-provider:")?;
        Self::ALL.into_iter().find(|provider| provider.id() == id)
    }

    pub(crate) fn credential(self) -> Option<String> {
        let key = std::env::var(self.env()).ok()?;
        let key = key.trim();
        (token_safe(key) && (self.google() || key.starts_with("pk."))).then(|| key.to_owned())
    }

    fn endpoint(self, key: &str, tile: TileId) -> String {
        let style = match self {
            Self::MapboxStreets => "streets-v12",
            Self::MapboxSatellite => "satellite-v9",
            Self::MapboxDark => "dark-v11",
            Self::MapboxLight => "light-v11",
            _ => unreachable!("Google uses session endpoints"),
        };
        format!(
            "https://api.mapbox.com/styles/v1/mapbox/{style}/tiles/256/{}/{}/{}?access_token={key}",
            tile.z, tile.x, tile.y
        )
    }
}

fn token_safe(value: &str) -> bool {
    !value.is_empty()
        && value.len() < 1024
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[derive(Deserialize)]
struct Session {
    session: String,
    #[serde(deserialize_with = "parse_expiry")]
    expiry: u64,
}
fn parse_expiry<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
struct Viewport {
    copyright: String,
    #[serde(default, rename = "maxZoomRects")]
    zoom_rects: Vec<ZoomRect>,
}

#[derive(Deserialize)]
struct ZoomRect {
    #[serde(rename = "maxZoom")]
    max_zoom: u8,
}

/// Viewport requests require strict longitude bounds, even for the two edge tiles.
fn viewport_query(tile: TileId) -> String {
    let bounds = tile.bounds_lon_lat();
    let lon = |v: f64| v.clamp(-179.999_999_9, 179.999_999_9);
    format!(
        "zoom={}&north={}&south={}&east={}&west={}",
        tile.z,
        bounds.max[1],
        bounds.min[1],
        lon(bounds.max[0]),
        lon(bounds.min[0]),
    )
}

type Sessions = [Option<Session>; 2];

#[derive(Default)]
pub(crate) struct ProviderClient {
    sessions: Mutex<Sessions>,
}

impl ProviderClient {
    pub(crate) fn download(
        &self,
        provider: Provider,
        user_agent: &str,
        tile: TileId,
    ) -> Result<(Vec<u8>, String), String> {
        let key =
            provider.credential().ok_or_else(|| format!("Set {} and restart Theta.", provider.env()))?;
        // Don't log URLs or response bodies, or follow redirects with credentialed requests.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .user_agent(user_agent)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        if !provider.google() {
            let bytes = read(agent.get(provider.endpoint(&key, tile)).call(), 4 * 1024 * 1024)?;
            return Ok((bytes, String::new()));
        }
        let session = self.session(provider, &agent, &key)?;
        // Use each tile's exact footprint so credits remain correct for a drawn parent
        // tile, partly loaded viewport, and antimeridian-wrapping view.
        let viewport = viewport_query(tile);
        let meta_url =
            format!("https://tile.googleapis.com/tile/v1/viewport?session={session}&key={key}&{viewport}");
        let meta_bytes = read(agent.get(meta_url).call(), 64 * 1024)?;
        let metadata: Viewport = serde_json::from_slice(&meta_bytes)
            .map_err(|_| "Google Maps returned invalid viewport metadata.")?;
        if metadata.copyright.trim().is_empty() {
            return Err("Google Maps returned no attribution for this tile.".into());
        }
        if !metadata.zoom_rects.is_empty() && metadata.zoom_rects.iter().all(|r| r.max_zoom < tile.z) {
            return Err("Google Maps has no coverage at this zoom. Zoom out and retry.".into());
        }
        let url = format!(
            "https://tile.googleapis.com/v1/2dtiles/{}/{}/{}?session={session}&key={key}",
            tile.z, tile.x, tile.y
        );
        let bytes = read(agent.get(url).call(), 4 * 1024 * 1024)?;
        Ok((bytes, metadata.copyright))
    }

    fn session(&self, provider: Provider, agent: &ureq::Agent, key: &str) -> Result<String, String> {
        let satellite = provider == Provider::GoogleSatellite;
        let index = usize::from(satellite);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions[index].as_ref().filter(|s| s.expiry > now.saturating_add(60)) {
            return Ok(session.session.clone());
        }
        let body = serde_json::json!({
            "mapType": if satellite { "satellite" } else { "roadmap" },
            "language": "en", "region": "AU", "scale": "scaleFactor1x"
        });
        let result = read(
            agent
                .post(format!("https://tile.googleapis.com/v1/createSession?key={key}"))
                .header("Content-Type", "application/json")
                .send(body.to_string()),
            64 * 1024,
        )?;
        let session: Session =
            serde_json::from_slice(&result).map_err(|_| "Google Maps returned an invalid tile session.")?;
        if !token_safe(&session.session) || session.expiry <= now {
            return Err("Google Maps returned an invalid or expired tile session.".into());
        }
        let value = session.session.clone();
        sessions[index] = Some(session);
        Ok(value)
    }
}

fn read(reply: Result<ureq::http::Response<ureq::Body>, ureq::Error>, max: u64) -> Result<Vec<u8>, String> {
    let mut reply = reply.map_err(|e| match e {
        ureq::Error::StatusCode(s) => format!("Tile provider returned HTTP {s}."),
        _ => "Could not connect to the tile provider.".into(),
    })?;
    if !reply.status().is_success() {
        return Err(format!("Tile provider returned HTTP {}.", reply.status()));
    }
    reply
        .body_mut()
        .with_config()
        .limit(max)
        .read_to_vec()
        .map_err(|_| "Could not read the tile provider response.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_have_stable_credential_free_identifiers() {
        for p in Provider::ALL {
            assert_eq!(Provider::parse(&p.template()), Some(p));
            assert!(!p.template().contains('?'));
        }
        assert_eq!(Provider::parse("https://api.mapbox.com/anything"), None);
        assert_eq!(Provider::parse("theta-provider:unknown"), None);
    }

    #[test]
    fn credential_query_cannot_inject_other_parameters() {
        assert!(token_safe("pk.Example_1-2"));
        for bad in ["", "a&b", "a?x", "a#q", "a/b", "a\nb"] {
            assert!(!token_safe(bad));
        }
    }

    #[test]
    fn google_world_viewport_stays_within_strict_longitude_bounds() {
        let world = viewport_query(TileId { z: 0, x: 0, y: 0 });
        assert!(world.contains("&east=179.9999999&west=-179.9999999"), "{world}");
        let metadata: Viewport =
            serde_json::from_str(r#"{"copyright":"Map data","maxZoomRects":[{"maxZoom":19}]}"#).unwrap();
        assert_eq!(metadata.zoom_rects[0].max_zoom, 19);
    }

    #[test]
    fn google_session_expiration_and_mapbox_xyz_contract() {
        let s: Session = serde_json::from_str(r#"{"session":"abc","expiry":"1797048720"}"#).unwrap();
        assert_eq!(s.expiry, 1797048720);
        assert_eq!(
            Provider::MapboxDark.endpoint("pk.sample", TileId { z: 3, x: 4, y: 2 }),
            "https://api.mapbox.com/styles/v1/mapbox/dark-v11/tiles/256/3/4/2?access_token=pk.sample"
        );
    }
}
