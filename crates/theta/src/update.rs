//! On-demand release discovery. Installers are never downloaded or launched here.
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, Window, div, px,
};
use semver::Version;
use serde::Deserialize;
use std::time::Duration;

const API: &str = "https://api.github.com/repos/JesseWilliamson/Theta/releases?per_page=100";
const RELEASES: &str = "https://github.com/JesseWilliamson/Theta/releases";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
struct Asset {
    name: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

struct Update {
    version: Version,
    tag: String,
    asset: String,
}

fn preferred_asset(version: &str, os: &str, arch: &str, assets: &[Asset]) -> Option<String> {
    let names = match (os, arch) {
        ("windows", "x86_64") => vec![
            format!("theta-{version}-windows-x86_64-setup.exe"),
            format!("theta-{version}-windows-x86_64.zip"),
        ],
        ("macos", arch @ ("aarch64" | "x86_64")) => {
            let arch = if arch == "aarch64" { "arm64" } else { arch };
            vec![format!("Theta-{version}-macos-{arch}.dmg"), format!("Theta-{version}-macos-{arch}.zip")]
        }
        ("linux", "x86_64") => vec![
            format!("theta-{version}-linux-amd64.deb"),
            format!("theta-{version}-linux-x86_64.tar.gz"),
            format!("Theta-{version}-linux-x86_64.AppImage"),
        ],
        _ => return None,
    };
    names.into_iter().find(|name| assets.iter().any(|a| a.name == *name))
}

fn newest(bytes: &[u8], current: &Version, os: &str, arch: &str) -> serde_json::Result<Option<Update>> {
    let releases: Vec<Release> = serde_json::from_slice(bytes)?;
    Ok(releases
        .into_iter()
        .filter_map(|r| {
            let version = Version::parse(r.tag_name.strip_prefix('v')?).ok()?;
            if r.draft
                || (current.pre.is_empty() && (r.prerelease || !version.pre.is_empty()))
                || !version.cmp_precedence(current).is_gt()
            {
                return None;
            }
            // A newer release for another platform must not hide an installable update.
            let asset = preferred_asset(&version.to_string(), os, arch, &r.assets)?;
            Some(Update { version, tag: r.tag_name, asset })
        })
        .max_by(|a, b| a.version.cmp_precedence(&b.version)))
}

fn fetch() -> anyhow::Result<Option<Update>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .build()
        .into();
    let mut response = agent
        .get(API)
        .header("User-Agent", concat!("Theta/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .call()?;
    let bytes = response.body_mut().with_config().limit(2 * 1024 * 1024).read_to_vec()?;
    Ok(newest(&bytes, &Version::parse(CURRENT)?, std::env::consts::OS, std::env::consts::ARCH)?)
}

enum State {
    Checking,
    Current,
    Available(Update),
    Unavailable,
}

struct UpdateDialog(State);

impl Render for UpdateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = match &self.0 {
            State::Checking => format!("Checking GitHub for updates to Theta {CURRENT}…"),
            State::Current => format!("No compatible newer installer was found for Theta {CURRENT}."),
            State::Available(u) => format!("Theta {} is available. You’re running {CURRENT}.", u.version),
            State::Unavailable => "Couldn’t check GitHub. You can still look at the releases page.".into(),
        };
        let (caption, url) = match &self.0 {
            State::Available(u) => ("View release and installers", format!("{RELEASES}/tag/{}", u.tag)),
            _ => ("View GitHub releases", RELEASES.into()),
        };
        let asset = match &self.0 {
            State::Available(u) => Some(u.asset.as_str()),
            _ => None,
        };
        let mut body = v_flex().gap_3().child(div().child(message));
        if let Some(asset) = asset {
            body = body.child(div().child(format!("Install option for this computer: {asset}")));
        }
        body.child(
            Button::new("theta-view-releases").label(caption).on_click(move |_, _, cx| cx.open_url(&url)),
        )
    }
}

pub(crate) fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| UpdateDialog(State::Checking));
    let dialog_view = view.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.title("Check for Updates").w(px(520.)).bg(cx.theme().popover).child(dialog_view.clone())
    });
    view.update(cx, |_, cx| {
        let worker = crate::runtime::spawn(async { tokio::task::spawn_blocking(fetch).await });
        cx.spawn(async move |view, cx| {
            let state = match worker.await {
                Ok(Ok(Ok(Some(update)))) => State::Available(update),
                Ok(Ok(Ok(None))) => State::Current,
                _ => State::Unavailable,
            };
            view.update(cx, |dialog, cx| {
                dialog.0 = state;
                cx.notify();
            })
            .ok();
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Vec<u8> {
        serde_json::to_vec(&json!([
            {"tag_name": "v2.0.0", "draft": true, "prerelease": false, "assets": [{"name": "draft.exe"}]},
            {"tag_name": "v1.1.0-alpha.10", "draft": false, "prerelease": true, "assets": [{"name": "theta-1.1.0-alpha.10-windows-x86_64-setup.exe"}]},
            {"tag_name": "v1.1.0-alpha.2", "draft": false, "prerelease": true, "assets": [{"name": "preview.zip"}]},
            {"tag_name": "v1.2.0", "draft": false, "prerelease": false, "assets": []},
            {"tag_name": "v1.0.1", "draft": false, "prerelease": false, "assets": [{"name": "theta-1.0.1-windows-x86_64.zip"},{"name": "theta-1.0.1-windows-x86_64-setup.exe"}]},
            {"tag_name": "v../malicious", "draft": false, "prerelease": false, "assets": [{"name": "hostile"}]}
        ])).unwrap()
    }

    #[test]
    fn stable_channel_skips_preview_draft_and_source_only_releases() {
        let current = Version::parse("1.0.0").unwrap();
        let u = newest(&fixture(), &current, "windows", "x86_64").unwrap().unwrap();
        assert_eq!(u.tag, "v1.0.1");
        assert_eq!(u.asset, "theta-1.0.1-windows-x86_64-setup.exe");
    }

    #[test]
    fn preview_compares_numeric_identifiers_and_never_downgrades() {
        let current = Version::parse("1.1.0-alpha.2").unwrap();
        let u = newest(&fixture(), &current, "windows", "x86_64").unwrap().unwrap();
        assert_eq!(u.tag, "v1.1.0-alpha.10");
        assert!(newest(&fixture(), &u.version, "windows", "x86_64").unwrap().is_none());
    }

    #[test]
    fn newer_release_for_another_platform_does_not_hide_windows_update() {
        let releases = json!([
            {
                "tag_name": "v0.1.0-alpha.13", "draft": false, "prerelease": true,
                "assets": [{"name": "Theta-0.1.0-alpha.13-macos-arm64.dmg"}, {"name": "SHA256SUMS"}]
            },
            {
                "tag_name": "v0.1.0-alpha.12", "draft": false, "prerelease": true,
                "assets": [{"name": "theta-0.1.0-alpha.12-windows-x86_64-setup.exe"}]
            }
        ]);
        let current = Version::parse("0.1.0-alpha.11").unwrap();
        let bytes = serde_json::to_vec(&releases).unwrap();
        let update = newest(&bytes, &current, "windows", "x86_64").unwrap().unwrap();
        assert_eq!(update.tag, "v0.1.0-alpha.12");
        assert_eq!(update.asset, "theta-0.1.0-alpha.12-windows-x86_64-setup.exe");

        let bytes = serde_json::to_vec(&json!([releases[0]])).unwrap();
        assert!(newest(&bytes, &current, "windows", "x86_64").unwrap().is_none());
    }

    #[test]
    fn picks_only_known_asset_formats_for_the_current_platform() {
        let assets = ["Theta-1.0.0-macos-x86_64.dmg", "Theta-1.0.0-macos-arm64.zip"]
            .map(|name| Asset { name: name.into() });
        assert_eq!(
            preferred_asset("1.0.0", "macos", "aarch64", &assets).as_deref(),
            Some("Theta-1.0.0-macos-arm64.zip"),
        );
        assert!(preferred_asset("1.0.0", "linux", "aarch64", &assets).is_none());
    }
}
