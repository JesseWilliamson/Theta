//! The map and globe use the same Meridian archive. Switching themes only changes presentation.
use theta_ui::settings::Settings;
pub use theta_ui::settings::{DARK_BASEMAP as DARK_ID, DEFAULT_BASEMAP as DEFAULT_ID};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Basemap {
    pub id: String,
    pub name: String,
    pub dark: bool,
}

impl Basemap {
    pub fn meridian_theme(&self) -> meridian_map::Theme {
        if self.dark { meridian_map::Theme::Dark } else { meridian_map::Theme::Default }
    }
}

fn presets() -> impl Iterator<Item = (&'static str, &'static str, meridian_map::Theme)> {
    use meridian_map::Theme::*;
    [
        (DEFAULT_ID, "Follow editor", Default),
        ("meridian-day", "Meridian Light", Default),
        (DARK_ID, "Meridian Dark", Dark),
    ]
    .into_iter()
}

fn basemap((id, name, theme): (&str, &str, meridian_map::Theme)) -> Basemap {
    Basemap { id: id.into(), name: name.into(), dark: theme.dark() }
}

pub fn builtins() -> Vec<Basemap> {
    presets().map(basemap).collect()
}

pub fn all(_: &Settings) -> Vec<Basemap> {
    builtins()
}

pub fn selected(settings: &Settings) -> Basemap {
    basemap(
        presets().find(|(id, _, _)| *id == settings.map_basemap).unwrap_or_else(|| presets().next().unwrap()),
    )
}

/// The original default id follows the editor so existing installs opt in too.
pub fn resolved(settings: &Settings, dark: bool) -> Basemap {
    if settings.map_basemap != DEFAULT_ID {
        return selected(settings);
    }
    let id = if dark { DARK_ID } else { "meridian-day" };
    basemap(presets().find(|p| p.0 == id).unwrap())
}

pub fn attribution_text(_: &Basemap) -> String {
    "© OpenStreetMap contributors · Protomaps · Natural Earth".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meridian_styles_are_selectable_and_credited() {
        let mut s = Settings::default();
        let list = all(&s);
        assert_eq!(list.len(), 3);
        for b in &list {
            let settings = Settings { map_basemap: b.id.clone(), ..Settings::default() };
            let restored = Settings::parse_lenient(&settings.to_pretty_json()).0;
            assert_eq!(&selected(&restored), b);
        }
        assert_eq!(list[0], selected(&s));
        assert_eq!(list[0].meridian_theme(), meridian_map::Theme::Default);
        s.map_basemap = DARK_ID.into();
        assert_eq!(list[2], selected(&s));
        assert_eq!(list[2].meridian_theme(), meridian_map::Theme::Dark);
        assert!(resolved(&s, false).dark);
        let mut auto = Settings::default();
        assert!(resolved(&auto, true).dark);
        assert!(!resolved(&auto, false).dark);
        auto.map_basemap = "meridian-day".into();
        assert!(!resolved(&auto, true).dark);
        assert!(list.iter().all(|b| attribution_text(b).contains("OpenStreetMap")));
    }
}
