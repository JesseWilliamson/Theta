//! The GPUI entity: toolbar, canvas, overlays, input handling.

use crate::core::{Core, grid_spec};
use crate::layout::card_origin;
use crate::measure_tool::format_units;
use crate::model::{GeometryHeight, MapEvent, MapFeature, MapLayer, RowInfo};
use crate::style::{LayerStyle, MapDefaults};
use crate::layers::{Legend, LegendBody};
use crate::palette::layer_color;
use crate::props::card_rows;
use crate::scene::{Colors, paint_map};
use crate::world::{Mode, lon_lat_to_world, world_to_lon_lat};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{Anchor, AnchoredPositionMode, anchored, deferred, point};
use gpui_kit::{
    AnyElement, App, AsyncApp, ClipboardItem, Context, CursorStyle, DispatchPhase, EventEmitter, FocusHandle,
    FontWeight, HitboxBehavior, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, PinchEvent, Render, ScrollDelta,
    ScrollEvent, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, canvas, div, hsla,
    px,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;
use theta_geo::{Coord, Feature, Geometry, describe, to_wkt};
use theta_ui::{CHROME_TEXT_SIZE, EmptyState, PANEL_HEADER_HEIGHT, Settings, data_surface, tool_button};

/// Pointer travel (px) below which a press-release is a click rather than a drag.
const CLICK_SLOP: f64 = 4.0;
/// Pixels panned per arrow / hjkl key press.
const KEY_PAN_PX: f64 = 90.0;
/// Zoom levels per wheel line and per pixel of precise (trackpad) scrolling.
const WHEEL_LEVELS_PER_LINE: f64 = 0.15;
const WHEEL_LEVELS_PER_PX: f64 = 1.0 / 240.0;

struct ContextMenu {
    /// Where the menu opened (viewport px).
    at: [f64; 2],
    /// Pointer position in the data's own coordinates (lon/lat or planar).
    coord: Coord,
    /// Feature under the pointer when it opened.
    feature: Option<usize>,
}

/// Counters of the tile and aggregation workers (see `MapPanel::take_layer_perf`).
#[derive(Clone, Copy, Debug, Default)]
pub struct LayerPerf {
    /// Tiles finished since the last call.
    pub tiles_built: u32,
    /// Tiles in the cache.
    pub tiles_cached: usize,
    /// Memory the cached tiles use.
    pub tile_cache_bytes: usize,
    /// Milliseconds the latest aggregation took on its worker thread.
    pub last_agg_ms: f64,
    /// Tiles the current view still waits for.
    pub tiles_missing: usize,
}

/// The map viewer entity.
pub struct MapPanel {
    pub(crate) core: Rc<RefCell<Core>>,
    focus: FocusHandle,
    pub(crate) layers_open: bool,
    /// Layer shown in the Layers panel.
    pub(crate) sel_layer: usize,
    /// Cursor of the Layers panel's keyboard navigation (see `layers_ui::targets`).
    pub(crate) panel_cursor: usize,
    /// The keyboard drives the panel (the focus ring is shown).
    pub(crate) panel_kbd: bool,
    pub(crate) layers_scroll: ScrollHandle,
    /// Styles the user set, by layer name, kept for the session so a new result with the same
    /// geometry column comes up styled the same way.
    pub(crate) saved_styles: HashMap<String, LayerStyle>,
    /// How much of the result is loaded.
    rows: Option<RowInfo>,
    menu: Option<ContextMenu>,
    /// A data set is being projected and indexed on a worker.
    preparing: Option<usize>,
    /// Counts builds so a slow one never replaces a newer data set.
    build_gen: u64,
    _tasks: Vec<Task<()>>,
    _settings: gpui_kit::Subscription,
}

impl EventEmitter<MapEvent> for MapPanel {}

/// The basemap in force: a test hook (`THETA_TILE_URL_OVERRIDE`) wins over settings.
fn current_basemap(cx: &App) -> crate::basemap::Basemap {
    let mut b = crate::basemap::selected(Settings::get(cx));
    if let Some(url) = std::env::var("THETA_TILE_URL_OVERRIDE").ok().filter(|s| !s.trim().is_empty()) {
        b.template = Some(url);
    }
    b
}

/// The settings' map defaults as the layer model takes them.
pub(crate) fn map_defaults(s: &Settings) -> MapDefaults {
    MapDefaults {
        heatmap_threshold: s.map_heatmap_threshold,
        palette: MapDefaults::palette_from_id(&s.map_palette),
        detail_px: s.map_tile_detail,
        point_budget: s.map_point_budget,
    }
}

impl MapPanel {
    fn provider_attribution(&self, core: &Core, size: [f64; 2]) -> Option<AnyElement> {
        use crate::providers::Provider;
        use std::sync::OnceLock;

        static GOOGLE: OnceLock<Option<Arc<gpui_kit::RenderImage>>> = OnceLock::new();
        static MAPBOX: OnceLock<Option<Arc<gpui_kit::RenderImage>>> = OnceLock::new();
        let provider = core.basemap_info.provider()?;
        let crate::camera::Camera::Geo(view) = core.camera else { return None };
        let rgb_ink = gpui_kit::rgb(0x252525);
        let panel = h_flex()
            .id("basemap-provider-credits")
            .absolute()
            .right(px(0.))
            .bottom(px(0.))
            .max_w(px((size[0] - 8.0).max(60.0) as f32))
            .flex_wrap()
            .gap_x_2()
            .bg(gpui_kit::rgb(0xffffff))
            .px(px(10.))
            .pt(px(10.))
            .pb(px(5.))
            .text_size(px(12.))
            .text_color(rgb_ink);
        if provider.google() {
            let credits: std::collections::BTreeSet<_> = view.visible_tiles_capped(core.tiles.max_zoom)
                .into_iter().filter_map(|(tile, _, _)| {
                    core.tiles.image(tile).map(|image| image.attribution.as_str())
                }).filter(|text| !text.is_empty()).collect();
            if credits.is_empty() {
                return None;
            }
            let logo = GOOGLE.get_or_init(|| crate::decode::decode_tile(include_bytes!("../assets/google-maps.png")).ok());
            let mut panel = panel;
            panel = if let Some(logo) = logo {
                panel.child(div().id("google-maps-logo").aria_label("Google Maps")
                    .child(gpui_kit::img(logo.clone()).w(px(81.1)).h(px(17.))))
            } else {
                panel.child("Google Maps")
            };
            return Some(panel.child(credits.into_iter().collect::<Vec<_>>().join(" • ")).into_any_element());
        }

        let logo = MAPBOX.get_or_init(|| crate::decode::decode_tile(include_bytes!("../assets/mapbox.png")).ok());
        let link = |id: &'static str, label: &'static str, url: String| {
            div().id(id).cursor_pointer().underline().child(label)
                .on_click(move |_, _, cx| cx.open_url(&url))
        };
        let mut panel = panel;
        if let Some(logo) = logo {
            panel = panel.child(div().id("mapbox-logo").cursor_pointer()
                .child(gpui_kit::img(logo.clone()).w(px(88.)).h(px(23.)))
                .on_click(|_, _, cx| cx.open_url("https://www.mapbox.com/")));
        }
        panel = panel.child(link("mapbox-credit", "© Mapbox", "https://www.mapbox.com/".into()))
            .child(link("osm-credit", "© OpenStreetMap", "https://www.openstreetmap.org/copyright".into()))
            .child(link("mapbox-feedback", "Improve this map", format!(
                "https://apps.mapbox.com/feedback/#/{}/{}/{}", view.center[0], view.center[1], view.zoom,
            )));
        if provider == Provider::MapboxSatellite {
            panel = panel.child(link("maxar-credit", "© Maxar", "https://www.maxar.com/".into()));
        }
        Some(panel.into_any_element())
    }

    /// A panel with no content (shows the empty state).
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        ensure_bindings(cx);
        cx.on_release(|panel, app| {
            let mut core = panel.core.borrow_mut();
            let mut retired = std::mem::take(&mut core.ls.retired);
            core.ls.curved_label_rasters.retire_all(&mut retired);
            if !retired.is_empty() {
                // Defer until the current window is back in App's live-window set.
                app.defer(move |app| {
                    for image in retired {
                        app.drop_image(image, None);
                    }
                });
            }
        }).detach();
        let core = Rc::new(RefCell::new(Core::new(theta_ui::settings::DEFAULT_TILE_URL.to_string())));
        core.borrow_mut().apply_basemap(&current_basemap(cx));
        core.borrow_mut().set_defaults(map_defaults(Settings::get(cx)));
        let rx = core.borrow().tiles.loader.results.clone();
        let task = cx.spawn(async move |this, cx: &mut AsyncApp| {
            while let Ok(result) = rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.core.borrow_mut().tiles.accept(result) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let (vrx, arx) = {
            let c = core.borrow();
            (c.ls.pool.results.clone(), c.ls.agg_worker.results.clone())
        };
        let vtask = cx.spawn(async move |this, cx: &mut AsyncApp| {
            while let Ok(done) = vrx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.core.borrow_mut().accept_tile(done) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let atask = cx.spawn(async move |this, cx: &mut AsyncApp| {
            while let Ok(done) = arx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.core.borrow_mut().accept_agg(done) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let mut tasks = vec![task, vtask, atask];
        if std::env::var_os("THETA_MAP_STATS").is_some() {
            // Benchmark aid: paint timing and worker counters once a second on stderr.
            tasks.push(cx.spawn(async move |this, cx: &mut AsyncApp| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    let alive = this.update(cx, |this, _| {
                        let (frames, avg, max) = this.take_paint_stats();
                        let lp = this.take_layer_perf();
                        if frames > 0 || lp.tiles_built > 0 {
                            eprintln!(
                                "map: {frames} frames, avg {avg:.2} ms, max {max:.2} ms; tiles built {} cached {} ({} KB) missing {}; aggregation {:.0} ms",
                                lp.tiles_built,
                                lp.tiles_cached,
                                lp.tile_cache_bytes / 1024,
                                lp.tiles_missing,
                                lp.last_agg_ms
                            );
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }
        MapPanel {
            core,
            focus: cx.focus_handle(),
            layers_open: false,
            sel_layer: 0,
            panel_cursor: 0,
            panel_kbd: false,
            layers_scroll: ScrollHandle::new(),
            saved_styles: HashMap::new(),
            rows: None,
            menu: None,
            preparing: None,
            build_gen: 0,
            _tasks: tasks,
            _settings: cx.observe_global::<theta_ui::settings::SettingsStore>(|_, cx| cx.notify()),
        }
    }

    /// Replace the content and fit the camera to it.
    ///
    /// Projecting, indexing and summarising the features is the slow part (seconds for a
    /// few hundred thousand rows), so it runs on a background thread and the window stays
    /// responsive; the previous content stays up, with a "Preparing" chip, until it is done.
    pub fn set_features(
        &mut self,
        layers: Vec<MapLayer>,
        features: Arc<Vec<MapFeature>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut layers = layers;
        for l in &mut layers {
            if l.style.is_none() {
                l.style = self.saved_styles.get(&l.name).cloned();
            }
        }
        self.build_gen += 1;
        let gen_ = self.build_gen;
        self.preparing = Some(features.len());
        self.layers_open = false;
        self.menu = None;
        let task = cx.background_executor().spawn(async move { crate::core::build(layers, features) });
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let built = task.await;
            this.update(cx, |this, cx| {
                if this.build_gen != gen_ {
                    return;
                }
                this.preparing = None;
                this.sel_layer = 0;
                this.core.borrow_mut().install(built);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Tell the map how much of the result it has, so it can offer "Load all".
    pub fn set_row_info(&mut self, info: Option<RowInfo>, cx: &mut Context<Self>) {
        if self.rows != info {
            self.rows = info;
            cx.notify();
        }
    }

    /// Mark that "Load all" is running (or finished) without replacing the other row facts.
    pub fn set_loading_all(&mut self, loading: bool, cx: &mut Context<Self>) {
        if let Some(r) = &mut self.rows
            && r.loading != loading
        {
            r.loading = loading;
            cx.notify();
        }
    }

    pub(crate) fn menu_close(&mut self) {
        self.menu = None;
    }

    /// Export the visible layers as a standalone deck.gl page: save it, or open it in the browser.
    pub fn export_deck(&mut self, open: bool, cx: &mut Context<Self>) {
        let input = crate::export::deck_input(&self.core.borrow(), "Theta map");
        let input = match input {
            Ok(i) => i,
            Err(m) => {
                cx.emit(MapEvent::Notice(m));
                return;
            }
        };
        let bytes = crate::deckgl::estimate_bytes(&input);
        let warning = match crate::deckgl::verdict(bytes) {
            crate::deckgl::Verdict::Refuse(m) => {
                cx.emit(MapEvent::Notice(m));
                return;
            }
            crate::deckgl::Verdict::Warn(m) => Some(m),
            crate::deckgl::Verdict::Ok => None,
        };
        // Writing a page of tens of megabytes takes seconds: off the UI thread.
        let task = cx.background_executor().spawn(async move { crate::deckgl::build(&input) });
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let built = task.await;
            this.update(cx, |_, cx| match built {
                Ok(html) => cx.emit(MapEvent::DeckHtml { html, open, warning }),
                Err(m) => cx.emit(MapEvent::Notice(m)),
            })
            .ok();
        })
        .detach();
    }

    /// Remove all content.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.build_gen += 1;
        self.preparing = None;
        self.rows = None;
        self.core.borrow_mut().clear();
        self.layers_open = false;
        self.menu = None;
        cx.notify();
    }

    /// Highlight the feature(s) of a result row and optionally fly to them.
    pub fn select_row(&mut self, row: Option<usize>, zoom_to: bool, cx: &mut Context<Self>) {
        self.core.borrow_mut().select_row(row, zoom_to);
        cx.notify();
    }

    /// `(frames, average ms, max ms)` of the paint work since the last call (CPU time spent
    /// building the scene, not GPU time); for benchmarks and the demo's stats line.
    pub fn take_paint_stats(&self) -> (u32, f64, f64) {
        let mut core = self.core.borrow_mut();
        let (n, total, max) = std::mem::take(&mut core.paint_stats);
        (n, if n > 0 { total / f64::from(n) } else { 0.0 }, max)
    }

    /// Background work counters since the last call, for benchmarks and the demo's stats line.
    pub fn take_layer_perf(&self) -> LayerPerf {
        let mut core = self.core.borrow_mut();
        let built = std::mem::take(&mut core.ls.perf.tiles_built);
        LayerPerf {
            tiles_built: built,
            tiles_cached: core.ls.tiles.len(),
            tile_cache_bytes: core.ls.tiles.bytes(),
            last_agg_ms: core.ls.perf.last_agg_ms,
            tiles_missing: core.ls.tiles_missing,
        }
    }

    /// The focus handle of the map surface (keyboard shortcuts work while it is focused).
    pub fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }

    // ---- commands -------------------------------------------------------------------

    fn fit(&mut self, cx: &mut Context<Self>) {
        self.core.borrow_mut().fit_all();
        cx.notify();
    }

    fn zoom(&mut self, delta: f64, cx: &mut Context<Self>) {
        let mut core = self.core.borrow_mut();
        let s = core.camera.size();
        core.zoom_by(delta, [s[0] / 2.0, s[1] / 2.0]);
        drop(core);
        cx.notify();
    }

    fn toggle_globe(&mut self, cx: &mut Context<Self>) {
        let mut core = self.core.borrow_mut();
        if core.is_empty() || core.prepared.mode != Mode::Geographic {
            return;
        }
        core.globe.active = !core.globe.active;
        core.anim.cancel();
        core.measuring = false;
        core.measure = crate::measure_tool::Measurement::new(core.metric());
        core.grid_shown = false;
        core.hover = None;
        core.pinned = None;
        core.pointer = None;
        core.drag = None;
        drop(core);
        self.menu = None;
        cx.notify();
    }

    fn set_globe_elevation(&mut self, layer: usize, mode: crate::globe::Elevation, cx: &mut Context<Self>) {
        let mut core = self.core.borrow_mut();
        let source = core.source.clone();
        let Some(layer_spec) = core.layers.get(layer).cloned() else { return };
        core.globe.set_elevation(layer, &layer_spec, mode, &source);
        core.hover = None;
        core.pinned = None;
        drop(core);
        cx.notify();
    }

    fn toggle_measure(&mut self, cx: &mut Context<Self>) {
        let mut core = self.core.borrow_mut();
        if core.globe.active {
            return;
        }
        core.measuring = !core.measuring;
        let metric = core.metric();
        core.measure = crate::measure_tool::Measurement::new(metric);
        core.hover = None;
        drop(core);
        self.menu = None;
        cx.notify();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let text = crate::export::geojson(&self.core.borrow());
        cx.emit(MapEvent::ExportGeoJson(text));
    }

    fn copy(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        cx.emit(MapEvent::CopyText(text));
    }

    // ---- input ----------------------------------------------------------------------

    fn key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
            return;
        }
        let modal = Settings::get(cx).keymap.is_modal();
        if k.modifiers.shift && k.key == "l" {
            // Shift-L opens the Layers panel (plain L pans right in the Helix keymap).
            if !self.core.borrow().is_empty() {
                if self.layers_open {
                    self.layers_open = false;
                    cx.notify();
                } else {
                    self.open_layers(true, cx);
                }
                cx.stop_propagation();
            }
            return;
        }
        if self.layers_open
            && !self.core.borrow().is_empty()
            && self.panel_key(k.key.as_str(), k.modifiers.shift, modal, cx)
        {
            cx.stop_propagation();
            return;
        }
        let key = k.key.as_str();
        let ch = k.key_char.as_deref().unwrap_or("");
        let handled = match key {
            "escape" => {
                self.escape();
                true
            }
            "left" => self.pan_key(-KEY_PAN_PX, 0.0),
            "right" => self.pan_key(KEY_PAN_PX, 0.0),
            "up" => self.pan_key(0.0, -KEY_PAN_PX),
            "down" => self.pan_key(0.0, KEY_PAN_PX),
            "h" if modal => self.pan_key(-KEY_PAN_PX, 0.0),
            "l" if modal => self.pan_key(KEY_PAN_PX, 0.0),
            "k" if modal => self.pan_key(0.0, -KEY_PAN_PX),
            "j" if modal => self.pan_key(0.0, KEY_PAN_PX),
            "0" => {
                self.core.borrow_mut().fit_all();
                true
            }
            "g" => {
                self.toggle_globe(cx);
                true
            }
            "m" => {
                self.toggle_measure(cx);
                true
            }
            _ if key == "=" || key == "+" || ch == "+" => {
                self.zoom(1.0, cx);
                true
            }
            _ if key == "-" || ch == "-" => {
                self.zoom(-1.0, cx);
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn pan_key(&mut self, dx: f64, dy: f64) -> bool {
        self.core.borrow_mut().nudge(dx, dy);
        true
    }

    fn escape(&mut self) {
        if self.menu.take().is_some() || std::mem::take(&mut self.layers_open) {
            return;
        }
        let mut core = self.core.borrow_mut();
        if core.measuring {
            core.measuring = false;
            let metric = core.metric();
            core.measure = crate::measure_tool::Measurement::new(metric);
        } else {
            core.selected_row = None;
            core.pinned = None;
        }
    }

    fn mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        origin: [f64; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let p = [f64::from(ev.position.x) - origin[0], f64::from(ev.position.y) - origin[1]];
        self.menu = None;
        self.layers_open = false;
        let mut core = self.core.borrow_mut();
        match ev.button {
            MouseButton::Left => {
                core.anim.cancel();
                core.drag = Some(crate::core::Drag { last: p, travel: 0.0 });
                if ev.click_count >= 2 {
                    if core.measuring {
                        core.measure.close();
                    } else {
                        core.zoom_by(1.0, p);
                    }
                }
            }
            MouseButton::Right => {
                let feature = if core.measuring { None } else { core.hit_at(p) };
                let coord = core.pointer_coord(p);
                drop(core);
                self.menu = coord.map(|coord| ContextMenu { at: p, coord, feature });
            }
            _ => {}
        }
        cx.notify();
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, origin: [f64; 2], hovered: bool, cx: &mut Context<Self>) {
        let p = [f64::from(ev.position.x) - origin[0], f64::from(ev.position.y) - origin[1]];
        let mut core = self.core.borrow_mut();
        if let Some(d) = core.drag.as_mut() {
            if ev.pressed_button == Some(MouseButton::Left) {
                let (dx, dy) = (p[0] - d.last[0], p[1] - d.last[1]);
                d.last = p;
                d.travel += dx.hypot(dy);
                if d.travel > CLICK_SLOP {
                    core.pan_by(dx, dy);
                    core.hover = None;
                }
                core.pointer = Some(p);
                drop(core);
                cx.notify();
                return;
            }
            core.drag = None;
        }
        if !hovered {
            if core.pointer.take().is_some() || core.hover.take().is_some() {
                drop(core);
                cx.notify();
            }
            return;
        }
        core.pointer = Some(p);
        let hit = if core.measuring { None } else { core.hit_at(p) };
        core.hover = hit;
        drop(core);
        cx.notify();
    }

    fn mouse_up(&mut self, ev: &MouseUpEvent, origin: [f64; 2], cx: &mut Context<Self>) {
        if ev.button != MouseButton::Left {
            return;
        }
        let p = [f64::from(ev.position.x) - origin[0], f64::from(ev.position.y) - origin[1]];
        let mut core = self.core.borrow_mut();
        let Some(d) = core.drag.take() else { return };
        if d.travel > CLICK_SLOP || ev.click_count >= 2 {
            return;
        }
        if core.measuring {
            let c = core.measure_coord_at(p);
            core.measure.push(c);
            drop(core);
            cx.notify();
            return;
        }
        if !core.globe.active
            && let Some((_, c)) = core.cluster_under(p)
            && c.count > 1
        {
            core.zoom_to_cluster(&c);
            drop(core);
            cx.notify();
            return;
        }
        match core.hit_at(p) {
            Some(i) => {
                let row = core.prepared.features[i].row;
                core.selected_row = Some(row);
                core.pinned = Some(crate::core::Pinned { feature: i, at: p });
                drop(core);
                cx.emit(MapEvent::FeatureClicked { row });
            }
            None => {
                core.selected_row = None;
                core.pinned = None;
            }
        }
        cx.notify();
    }

    fn scroll(&mut self, ev: &ScrollEvent, origin: [f64; 2], cx: &mut Context<Self>) {
        let p = [f64::from(ev.position.x) - origin[0], f64::from(ev.position.y) - origin[1]];
        let dy = match ev.delta {
            ScrollDelta::Lines(l) => f64::from(l.y) * WHEEL_LEVELS_PER_LINE,
            ScrollDelta::Pixels(d) => f64::from(d.y) * WHEEL_LEVELS_PER_PX,
        };
        if dy == 0.0 {
            return;
        }
        self.core.borrow_mut().zoom_by(dy, p);
        cx.notify();
    }

    fn pinch(&mut self, ev: &PinchEvent, origin: [f64; 2], cx: &mut Context<Self>) {
        let p = [f64::from(ev.position.x) - origin[0], f64::from(ev.position.y) - origin[1]];
        // `delta` is a relative scale change (0.1 = +10%), i.e. log2(1 + d) levels.
        let levels = f64::from(1.0 + ev.delta).max(0.01).log2();
        self.core.borrow_mut().zoom_by(levels, p);
        cx.notify();
    }
}

// ---- rendering ------------------------------------------------------------------------

pub(crate) struct Theme {
    pub(crate) bg: Hsla,
    pub(crate) fg: Hsla,
    pub(crate) muted_fg: Hsla,
    pub(crate) border: Hsla,
    pub(crate) popover: Hsla,
    pub(crate) hover: Hsla,
    pub(crate) accent: Hsla,
    pub(crate) warning: Hsla,
}

pub(crate) fn chip(t: &Theme) -> gpui_kit::Div {
    h_flex()
        .gap_1p5()
        .items_center()
        .px_2()
        .h(px(22.))
        .rounded(px(5.))
        .border_1()
        .border_color(t.border)
        .bg(t.popover.opacity(0.94))
        .text_size(px(11.))
        .text_color(t.fg)
}

pub(crate) fn muted_text(t: &Theme, s: impl Into<SharedString>) -> gpui_kit::Div {
    div().text_size(px(11.)).text_color(t.muted_fg).child(s.into())
}

fn menu_item(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    t: &Theme,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .px_2()
        .h(px(24.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .text_size(px(12.))
        .text_color(if enabled { t.fg } else { t.muted_fg.opacity(0.6) })
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(t.hover)))
        .child(label)
}

/// Text with a 1px halo in the background colour, legible on any tile colour.
fn haloed(t: &Theme, text: String, color: Hsla) -> AnyElement {
    let halo = t.bg.opacity(0.9);
    let copy = |dx: f32, dy: f32| {
        div()
            .absolute()
            .left(px(dx))
            .top(px(dy))
            .whitespace_nowrap()
            .text_size(px(10.))
            .text_color(halo)
            .child(text.clone())
    };
    div()
        .relative()
        .child(copy(-1., 0.))
        .child(copy(1., 0.))
        .child(copy(0., -1.))
        .child(copy(0., 1.))
        .child(div().relative().whitespace_nowrap().text_size(px(10.)).text_color(color).child(text.clone()))
        .into_any_element()
}

/// The scale bar: label over a 1px rule with a small tick at each end, bottom-right, `above`
/// px up from the bottom edge (clear of the attribution).
fn scale_bar(t: &Theme, bar_px: f32, label: String, above: f32) -> AnyElement {
    let ink = t.fg.opacity(0.8);
    let rule = |w: f32, h: f32, x: f32, y: f32, c: Hsla| {
        div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h)).bg(c)
    };
    let halo = t.bg.opacity(0.55);
    v_flex()
        .absolute()
        .right(px(8.))
        .bottom(px(above))
        .items_end()
        .gap(px(1.))
        .child(haloed(t, label, t.fg.opacity(0.8)))
        .child(
            div()
                .relative()
                .w(px(bar_px + 2.))
                .h(px(6.))
                // Halo first (3px wider than the ink), then the ink on top.
                .child(rule(bar_px + 2., 3., 0., 2., halo))
                .child(rule(3., 6., 0., 0., halo))
                .child(rule(3., 6., bar_px - 1., 0., halo))
                .child(rule(bar_px, 1., 1., 3., ink))
                .child(rule(1., 5., 1., 0., ink))
                .child(rule(1., 5., bar_px, 0., ink)),
        )
        .into_any_element()
}

/// Show `el` at `at` (px from the map's top-left) on the window-level overlay layer, clamped
/// to stay inside the window: a hover card, menu or popover is then never clipped by the
/// bottom panel's bounds, however short the panel is dragged.
pub(crate) fn floating(at: [f64; 2], el: impl IntoElement) -> AnyElement {
    // `Local` positions are relative to where the anchored element sits in the layout, so it is
    // pinned to the top-left corner of the map area by a zero-size absolute wrapper: otherwise it
    // sits after the map canvas and every card and menu lands a canvas-height too low.
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_0()
        .child(
            deferred(
                anchored()
                    .position_mode(AnchoredPositionMode::Local)
                    .position(point(px(at[0] as f32), px(at[1] as f32)))
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(el),
            )
            .with_priority(2),
        )
        .into_any_element()
}

impl MapPanel {
    fn toolbar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let core = self.core.borrow();
        let has_data = !core.is_empty();
        let geographic = core.prepared.mode == Mode::Geographic;
        let globe = core.globe.active;
        let (basemap, dim, measuring) = (core.basemap, core.dim, core.measuring);
        let basemap_name = core.basemap_info.name.clone();
        let dark_basemap = core.basemap_info.dark || core.basemap_info.provider().is_some();
        let n_visible = core.layer_counts.iter().enumerate().filter(|(i, _)| core.layers[*i].visible).map(|(_, n)| n).sum::<usize>();
        drop(core);
        let sep = || div().w(px(1.)).h(px(14.)).mx_1().bg(t.border);
        h_flex()
            .h(PANEL_HEADER_HEIGHT)
            .flex_shrink_0()
            .px_3()
            .gap_0p5()
            .items_center()
            .border_b_1()
            .border_color(t.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_baseline()
                    .child(
                        div()
                            .text_size(CHROME_TEXT_SIZE)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.fg)
                            .child("Map"),
                    )
                    .when(has_data, |d| {
                        d.child(muted_text(
                            t,
                            format!("{n_visible} feature{}", if n_visible == 1 { "" } else { "s" }),
                        ))
                    }),
            )
            .child(
                Button::new("map-projection")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(if globe { IconName::Map } else { IconName::Globe }))
                    .label(if globe { "Flat map" } else { "Globe" })
                    .tooltip(if !geographic { "A known geographic CRS is needed for the globe" } else { "Switch flat map / globe (G)" })
                    .disabled(!has_data || !geographic)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_globe(cx))),
            )
            .child(
                tool_button("map-fit", IconName::Maximize, "Fit to data (0)")
                    .disabled(!has_data)
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
            )
            .child(
                tool_button("map-zoom-in", IconName::ZoomIn, "Zoom in (+)")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(1.0, cx))),
            )
            .child(
                tool_button("map-zoom-out", IconName::ZoomOut, "Zoom out (-)")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(-1.0, cx))),
            )
            .child(sep())
            .child(
                tool_button("map-basemap", IconName::Map, format!("Basemap: {basemap_name}"))
                    .disabled(!geographic || globe)
                    .selected(basemap && geographic && !globe)
                    .dropdown_menu(move |mut menu, _, cx| {
                        let current = crate::basemap::selected(Settings::get(cx)).id;
                        for b in crate::basemap::all(Settings::get(cx)) {
                            let id = b.id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(if b.configuration_hint().is_some() { format!("{} (key required)", b.name) } else { b.name.clone() }).checked(b.id == current).on_click(
                                    move |_, _, cx| {
                                        let id = id.clone();
                                        Settings::update(cx, move |s| s.map_basemap = id);
                                    },
                                ),
                            );
                        }
                        menu
                    }),
            )
            .child(
                tool_button(
                    "map-dim",
                    IconName::Contrast,
                    if dim { "Don't dim tiles in dark themes" } else { "Dim tiles in dark themes" },
                )
                .disabled(!geographic || !basemap || dark_basemap)
                .selected(dim && geographic && basemap && !dark_basemap)
                .on_click(cx.listener(|this, _, _, cx| {
                    let mut c = this.core.borrow_mut();
                    c.dim = !c.dim;
                    drop(c);
                    cx.notify();
                })),
            )
            .child(sep())
            .child(
                tool_button("map-measure", IconName::Ruler, if globe { "Measure in the flat map" } else { "Measure distance and area (m)" })
                    .disabled(!has_data || globe)
                    .selected(measuring)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_measure(cx))),
            )
            .child(
                tool_button("map-layers", IconName::Layers, "Layers")
                    .disabled(!has_data)
                    .selected(self.layers_open)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.layers_open {
                            this.layers_open = false;
                            cx.notify();
                        } else {
                            this.open_layers(false, cx);
                        }
                    })),
            )
            .child(
                tool_button("map-deck", IconName::ExternalLink, "Open in deck.gl")
                    .disabled(!has_data || !geographic)
                    .on_click(cx.listener(|this, _, _, cx| this.export_deck(true, cx))),
            )
            .child({
                let entity = cx.entity().downgrade();
                tool_button("map-export", IconName::Download, "Export")
                    .disabled(!has_data)
                    .dropdown_menu(move |menu, _, _| {
                        let (a, b) = (entity.clone(), entity.clone());
                        menu.item(PopupMenuItem::new("GeoJSON\u{2026}").on_click(move |_, _, cx| {
                            a.update(cx, |this, cx| this.export(cx)).ok();
                        }))
                        .item(PopupMenuItem::new("deck.gl HTML\u{2026}").on_click(move |_, _, cx| {
                            b.update(cx, |this, cx| this.export_deck(false, cx)).ok();
                        }))
                    })
            })
    }

    fn globe_controls(&self, core: &Core, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        use crate::globe::{AltitudeScale, Elevation};
        let layers: Vec<_> = core.layers.iter().enumerate().filter_map(|(i, layer)| {
            if !layer.visible {
                return None;
            }
            let stats = core.ls.stats.get(i)?;
            let cols = stats.iter().enumerate().filter(|(_, c)| c.numeric)
                .map(|(j, col)| (j, col.name.clone(), layer.geometry_height(j))).collect::<Vec<_>>();
            if cols.is_empty() { return None; }
            Some((i, layer.name.clone(), core.globe.elevation.get(i).cloned().unwrap_or_default(), cols))
        }).collect();
        let has_numeric = !layers.is_empty();
        let entity = cx.entity().downgrade();
        let any_altitude = layers.iter().any(|(_, _, mode, _)| matches!(mode, Elevation::Altitude(_, _)));
        let any_bars = layers.iter().any(|(_, _, mode, _)| matches!(mode, Elevation::Bars(_)));
        let exaggerated = layers.iter().any(|(_, _, mode, _)| matches!(mode, Elevation::Altitude(_, AltitudeScale::Overview)));
        let active: Vec<_> = layers.iter().filter_map(|(_, _, mode, cols)|
            mode.column().and_then(|i| cols.iter().find(|(j, _, _)| *j == i).map(|(_, name, _)| name.clone()))
        ).collect();
        let explain = match (any_altitude, any_bars, exaggerated) {
            (true, true, true) => "Altitude up to ×100 · relative bars",
            (true, true, false) => "Altitude in metres · relative bars",
            (true, false, true) => "Altitude in metres · ×100 overview",
            (true, false, false) => "Altitude in metres · actual scale",
            (false, true, _) => "Bar heights relative to each layer",
            _ => "Drag to rotate · scroll to zoom",
        };
        v_flex()
            .absolute().top(px(8.)).right(px(8.)).gap_1().items_end()
            .child(
                h_flex().gap_1().rounded(px(6.)).border_1().border_color(t.border).bg(t.popover.opacity(0.96)).px_1().py(px(2.))
                    .occlude()
                    .child(Button::new("globe-overview").ghost().xsmall().label("Overview").tooltip("Zoom back out without changing direction").on_click(cx.listener(|this, _, _, cx| {
                        let mut c = this.core.borrow_mut();
                        c.globe.camera = c.globe.camera.overview();
                        c.hover = None;
                        c.pinned = None;
                        drop(c);
                        cx.notify();
                    })))
                    .child(Button::new("globe-height").ghost().xsmall().label("3D height")
                        .tooltip(if has_numeric { "Use an altitude or another numeric result column for height" } else { "Add a numeric column to your query to use 3D height" })
                        .disabled(!has_numeric)
                        .dropdown_menu(move |mut menu, window, cx| {
                            for (i, layer, current, columns) in layers.iter().cloned() {
                                let e = entity.clone();
                                let options = move |m: PopupMenu, w: &mut Window, cx: &mut Context<PopupMenu>| {
                                    let flat = e.clone();
                                    let m = m.item(PopupMenuItem::new("On the surface").checked(current == Elevation::Surface)
                                        .on_click(move |_, _, cx| { flat.update(cx, |this, cx| this.set_globe_elevation(i, Elevation::Surface, cx)).ok(); }));
                                    let mut m = m;
                                    for (label, scale) in [("Altitude (metres, ×100)", AltitudeScale::Overview), ("Altitude (metres, actual scale)", AltitudeScale::Actual)] {
                                        let altitude = e.clone();
                                        let alt_cols: Vec<_> = columns.iter().filter_map(|(j, name, provenance)| {
                                            metre_choice_label(name, *provenance).map(|label| (*j, label))
                                        }).collect();
                                        if alt_cols.is_empty() {
                                            continue;
                                        }
                                        let alt_check = current.clone();
                                        m = m.submenu(label, w, cx, move |mut m, _, _| {
                                            for (j, col) in alt_cols.iter().cloned() {
                                                let a = altitude.clone();
                                                m = m.item(PopupMenuItem::new(col).checked(alt_check == Elevation::Altitude(j, scale))
                                                    .on_click(move |_, _, cx| { a.update(cx, |this, cx| this.set_globe_elevation(i, Elevation::Altitude(j, scale), cx)).ok(); }));
                                            }
                                            m
                                        });
                                    }
                                    let bars = e.clone();
                                    let bar_cols = columns.clone();
                                    let bar_check = current.clone();
                                    m.submenu("Relative bars", w, cx, move |mut m, _, _| {
                                        for (j, col, _) in bar_cols.iter().cloned() {
                                            let b = bars.clone();
                                            m = m.item(PopupMenuItem::new(col).checked(bar_check == Elevation::Bars(j))
                                                .on_click(move |_, _, cx| { b.update(cx, |this, cx| this.set_globe_elevation(i, Elevation::Bars(j), cx)).ok(); }));
                                        }
                                        m
                                    })
                                };
                                if layers.len() == 1 {
                                    return options(menu, window, cx);
                                }
                                menu = menu.submenu(layer, window, cx, options);
                            }
                            menu
                        })),
            )
            .child(chip(t).child(explain))
            .when(active.len() == 1, |d| d.child(chip(t).max_w(px(230.)).truncate().child(active[0].clone())))
            .into_any_element()
    }

    fn feature_card(&self, core: &Core, id: usize, t: &Theme, pinned: bool) -> AnyElement {
        let f = &core.prepared.features[id];
        let src: &MapFeature = &core.source[f.src];
        let title = src.label.clone().unwrap_or_else(|| format!("Row {}", src.row + 1));
        let (rows, more) = card_rows(&src.properties);
        let layer = core.layers.get(f.layer);
        let color = layer_color(f.layer, true);
        let swatch = hsla(color.h, color.s, color.l, 1.0);
        v_flex()
            .w(px(CARD_W as f32))
            .gap_1()
            .p_2()
            .rounded(px(6.))
            .border_1()
            .border_color(if pinned { t.accent.opacity(0.6) } else { t.border })
            .bg(t.popover)
            .shadow_md()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(div().size(px(8.)).rounded_full().flex_shrink_0().bg(swatch))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.fg)
                            .truncate()
                            .child(title),
                    )
                    .when(core.layers.len() > 1, |d| {
                        d.children(
                            layer.map(|l| {
                                div().ml_auto().flex_shrink_0().child(muted_text(t, l.name.clone()))
                            }),
                        )
                    }),
            )
            .child(muted_text(t, describe(&src.feature)))
            .when_some(globe_height_inspection(core, id), |d, text| d.child(muted_text(t, text)))
            .when(!rows.is_empty(), |d| {
                d.child(div().h(px(1.)).my_0p5().bg(t.border)).children(rows.into_iter().map(|(k, v)| {
                    h_flex()
                        .gap_2()
                        .items_baseline()
                        .child(div().w(px(80.)).flex_shrink_0().truncate().child(muted_text(t, k)))
                        .child(
                            div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.fg).child(v),
                        )
                }))
            })
            .when(more > 0, |d| d.child(muted_text(t, format!("+{more} more"))))
            .into_any_element()
    }

    fn overlays(&self, t: &Theme, size: [f64; 2], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let core = self.core.borrow();
        let mut out: Vec<AnyElement> = Vec::new();

        // Warning / status chips, top-left.
        let mut chips = v_flex().absolute().top(px(8.)).left(px(8.)).gap_1();
        if core.prepared.skipped > 0 {
            let n = core.prepared.skipped;
            chips = chips.child(
                chip(t)
                    .border_color(t.warning.opacity(0.6))
                    .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.warning))
                    .child(format!("{n} feature{} skipped: unknown SRID", if n == 1 { "" } else { "s" })),
            );
        }
        if let Some(n) = self.preparing {
            chips = chips.child(chip(t).child(format!("Preparing {n} feature{}\u{2026}", if n == 1 { "" } else { "s" })));
        } else if !core.globe.active && (core.ls.tiles_missing > 0 || core.agg_pending()) {
            chips = chips.child(chip(t).child("Updating layers\u{2026}"));
        }
        if !core.globe.active && core.prepared.mode == Mode::Geographic && let Some(hint) = core.basemap_info.configuration_hint() {
            chips = chips.child(chip(t).child(hint));
        }
        if !core.globe.active && core.prepared.mode == Mode::Geographic && core.basemap && core.tiles.offline() {
            chips = chips.child(
                chip(t)
                    .child(Icon::new(IconName::WifiOff).size(px(12.)).text_color(t.muted_fg))
                    .child(if core.basemap_info.provider().is_some() {
                        core.tiles.last_error.clone().unwrap_or_else(|| "Basemap unavailable: check the provider key and quota.".into())
                    } else {
                        "Basemap unavailable — offline?".into()
                    })
                    .child(Button::new("map-retry").ghost().xsmall().label("Retry").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.core.borrow_mut().tiles.retry();
                            cx.notify();
                        },
                    ))),
            );
        }
        if let Some(info) = self.rows.filter(|r| r.more || r.capped || r.loading) {
            let loaded = crate::layer_rows::thousands(info.loaded);
            let text = if info.loading {
                format!("Loading all rows\u{2026} {loaded} so far")
            } else if info.capped {
                format!("Showing the first {loaded} rows, the most Load all fetches")
            } else {
                match info.estimate {
                    Some(m) if m as usize > info.loaded => {
                        format!("Showing {loaded} of about {} rows", crate::layer_rows::thousands(m as usize))
                    }
                    _ => format!("Showing the first {loaded} rows; there are more"),
                }
            };
            let can_load = info.more && !info.loading && !info.capped;
            chips = chips.child(
                chip(t)
                    .child(Icon::new(IconName::Info).size(px(12.)).text_color(t.muted_fg))
                    .child(text)
                    .when(can_load, |d| {
                        d.child(
                            Button::new("map-load-all")
                                .ghost()
                                .xsmall()
                                .label("Load all")
                                .tooltip("Load all rows (Ctrl-Shift-L)")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(MapEvent::LoadAll))),
                        )
                    }),
            );
        }
        for (layer, zoom) in core.ls.labels_waiting.iter().filter(|(l, _)| !core.globe.active && core.layers.get(*l).is_some_and(|x| x.visible) && core.kind(*l) == crate::LayerKind::Labels) {
            let name = core.layers.get(*layer).map_or("", |l| l.name.as_str());
            chips = chips.child(chip(t).child(format!("Zoom in to level {zoom:.0} to see the labels of {name}")));
        }
        let mut thinned: Vec<_> = core.ls.thinned.iter().filter(|(l, (s, w))| !core.globe.active && *s < *w && core.layers.get(**l).is_some_and(|l| l.visible)).collect();
        thinned.sort_by_key(|(l, _)| **l);
        for (layer, (shown, wanted)) in thinned {
            let name = core.layers.get(*layer).map_or("", |l| l.name.as_str());
            chips = chips.child(chip(t).child(format!(
                "{name}: showing {} of {} (point budget)",
                crate::layer_rows::thousands(*shown),
                crate::layer_rows::thousands(*wanted)
            )));
        }
        if core.measuring && core.measure.points.is_empty() {
            chips = chips.child(
                chip(t).child("Click to add points \u{00b7} double-click to close \u{00b7} Esc to exit"),
            );
        }
        if core.globe.active {
            if core.globe.thinned {
                chips = chips.child(chip(t).child("Some marks simplified for this view"));
            }
            out.push(self.globe_controls(&core, t, cx));
        }
        out.push(chips.into_any_element());

        // Grid labels.
        if core.grid_shown {
            let spec = grid_spec(&core.camera);
            for l in spec.vertical.iter().filter(|l| l.at > 24.0 && l.at < size[0] - 24.0) {
                out.push(
                    div()
                        .absolute()
                        .left(px(l.at as f32 + 3.0))
                        .bottom(px(2.))
                        .text_size(px(10.))
                        .text_color(t.muted_fg.opacity(0.9))
                        .child(l.label.clone())
                        .into_any_element(),
                );
            }
            for l in spec.horizontal.iter().filter(|l| l.at > 14.0 && l.at < size[1] - 40.0) {
                out.push(
                    div()
                        .absolute()
                        .top(px(l.at as f32 - 13.0))
                        .left(px(3.))
                        .text_size(px(10.))
                        .text_color(t.muted_fg.opacity(0.9))
                        .child(l.label.clone())
                        .into_any_element(),
                );
            }
        }

        // Attribution (always shown with a basemap) in the bottom-right corner, and a quiet
        // scale bar just above it: no box, a 1px rule with end ticks and a haloed label, so
        // it reads over light and dark tiles without drawing the eye.
        let paid = if !core.globe.active && core.prepared.mode == Mode::Geographic && core.basemap {
            self.provider_attribution(&core, size)
        } else {
            None
        };
        let attribution = if core.globe.active {
            Some("Land: Natural Earth".into())
        } else {
            (core.prepared.mode == Mode::Geographic && core.basemap && core.basemap_info.provider().is_none())
                .then(|| crate::basemap::attribution_text(&core.basemap_info))
                .filter(|s| !s.is_empty())
        };
        if let Some(mpp) = (!core.globe.active).then(|| core.camera.meters_per_pixel()).flatten() {
            let (bar_px, label) = theta_geo::nice_scale_bar(mpp, 100.0);
            if bar_px > 1.0 {
                let above = if paid.is_some() { 40. } else if attribution.is_some() { 20. } else { 6. };
                out.push(scale_bar(t, bar_px as f32, label, above));
            }
        }
        if let Some(text) = attribution {
            out.push(
                div()
                    .absolute()
                    .right(px(0.))
                    .bottom(px(0.))
                    .max_w(px((size[0] - 8.0).max(80.0) as f32))
                    .px_1p5()
                    .py(px(1.))
                    .rounded_tl(px(4.))
                    .bg(t.bg.opacity(0.75))
                    .text_size(px(10.))
                    .text_color(t.muted_fg)
                    .child(text)
                    .into_any_element(),
            );
        }

        if let Some(paid) = paid {
            out.push(paid);
        }

        // Measure labels.
        if !core.measure.points.is_empty() {
            let m = &core.measure;
            let screen: Vec<[f64; 2]> = m.points.iter().map(|c| core.measure_screen(*c)).collect();
            let segs = m.segments();
            for (i, d) in segs.iter().enumerate() {
                let (a, b) = (screen[i], screen[(i + 1) % screen.len()]);
                if (a[0] - b[0]).hypot(a[1] - b[1]) < 46.0 {
                    continue;
                }
                let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
                out.push(
                    div()
                        .absolute()
                        .left(px(mid[0] as f32 - 28.))
                        .top(px(mid[1] as f32 - 18.))
                        .child(chip(t).h(px(18.)).px_1().text_size(px(10.)).child(m.format_len(*d)))
                        .into_any_element(),
                );
            }
            if screen.len() >= 2 {
                let mut summary = format!("Total {}", m.format_len(m.total()));
                if let Some(a) = m.area() {
                    summary.push_str(&format!("  \u{00b7}  Area {}", m.format_area(a)));
                }
                out.push(
                    div()
                        .absolute()
                        .bottom(px(30.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(chip(t).font_weight(FontWeight::MEDIUM).child(summary))
                        .into_any_element(),
                );
            }
        }

        // Cards.
        let hovered = core.hover.filter(|h| core.pinned.is_none_or(|p| p.feature != *h));
        if let (Some(h), Some(p)) = (hovered, core.pointer)
            && core.drag.is_none()
            && self.menu.is_none()
        {
            let o = card_origin(p, [CARD_W, card_height(&core, h)], size, 14.0);
            out.push(floating(o, self.feature_card(&core, h, t, false)));
        }
        if let Some(p) = core.pinned.filter(|p| p.feature < core.prepared.features.len()) {
            let o = card_origin(p.at, [CARD_W, card_height(&core, p.feature)], size, 14.0);
            out.push(floating(o, self.feature_card(&core, p.feature, t, true)));
        }

        // Layers popover.
        if self.layers_open {
            drop(core);
            out.push(self.layers_popover(t, size, cx));
            return self.overlays_tail(t, size, out, cx);
        }

        self.overlays_tail_with(t, size, out, cx, core)
    }

    fn overlays_tail(&self, t: &Theme, size: [f64; 2], out: Vec<AnyElement>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let core = self.core.borrow();
        self.overlays_tail_with(t, size, out, cx, core)
    }

    fn overlays_tail_with(
        &self,
        t: &Theme,
        size: [f64; 2],
        mut out: Vec<AnyElement>,
        cx: &mut Context<Self>,
        core: std::cell::Ref<'_, Core>,
    ) -> Vec<AnyElement> {
        // Legends, bottom-left.
        let legends = core.legends();
        if !legends.is_empty() {
            out.push(legend_overlay(t, &legends));
        }
        // Hover value of a hexagon or grid cell.
        if let Some(p) = core.pointer
            && !core.globe.active
            && core.drag.is_none()
            && self.menu.is_none()
            && core.hover.is_none()
            && let Some(text) = core.bin_hover(p)
        {
            let o = card_origin(p, [180.0, 24.0], size, 14.0);
            out.push(floating(o, chip(t).child(text)));
        }
        // Context menu.
        if let Some(m) = &self.menu {
            let coord = m.coord;
            let geographic = core.prepared.mode == Mode::Geographic;
            let feature = m.feature;
            let o = card_origin(m.at, [190.0, 82.0], size, 2.0);
            let coord_text = crate::export::coord_text(coord, geographic);
            let wkt_point =
                geographic.then(|| to_wkt(&Feature::new(Geometry::Point(Some(coord)), Some(4326)), Some(6)));
            let wkt_point = wkt_point
                .unwrap_or_else(|| to_wkt(&Feature::new(Geometry::Point(Some(coord)), None), Some(3)));
            let feature_wkt =
                feature.map(|i| to_wkt(&core.source[core.prepared.features[i].src].feature, None));
            let has_feature = feature_wkt.is_some();
            out.push(floating(
                o,
                v_flex()
                    .w(px(190.))
                    .p_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.popover)
                    .shadow_md()
                    .occlude()
                    .child(menu_item("map-cm-coords", "Copy coordinates", true, t).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.menu = None;
                            this.copy(coord_text.clone(), cx);
                            cx.notify();
                        },
                    )))
                    .child(menu_item("map-cm-point", "Copy as WKT point", true, t).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.menu = None;
                            this.copy(wkt_point.clone(), cx);
                            cx.notify();
                        },
                    )))
                    .child(menu_item("map-cm-feature", "Copy feature WKT", has_feature, t).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.menu = None;
                            if let Some(w) = feature_wkt.clone() {
                                this.copy(w, cx);
                            }
                            cx.notify();
                        }),
                    )),
            ));
        }
        out
    }

    fn status_bar(&self, t: &Theme) -> impl IntoElement {
        let core = self.core.borrow();
        let geographic = core.prepared.mode == Mode::Geographic;
        let pointer = core.pointer.and_then(|p| core.pointer_coord(p)).map(|c| {
            if geographic {
                format!("Lon {:.5}  Lat {:.5}", c[0], c[1])
            } else {
                format!("X {}  Y {}", format_units(c[0]), format_units(c[1]))
            }
        });
        let zoom = if core.globe.active {
            format!("Globe {:.1}×", core.globe.camera.zoom)
        } else if geographic {
            format!("Zoom {:.1}", core.camera.level())
        } else {
            let t = core.camera.transform();
            format!("{} units/px", format_units(1.0 / t.scale[0].abs()))
        };
        let n = core.layer_counts.iter().enumerate().filter(|(i, _)| core.layers[*i].visible).map(|(_, n)| n).sum::<usize>();
        let mut parts: Vec<String> = Vec::new();
        parts.push(pointer.unwrap_or_else(|| "\u{2014}".into()));
        parts.push(zoom);
        parts.push(format!("{n} feature{}", if n == 1 { "" } else { "s" }));
        if !core.prepared.crs_note.is_empty() {
            parts.push(core.prepared.crs_note.clone());
        }
        h_flex()
            .h(px(22.))
            .flex_shrink_0()
            .px_3()
            .items_center()
            .border_t_1()
            .border_color(t.border)
            .gap_3()
            .overflow_hidden()
            .children(parts.into_iter().enumerate().map(|(i, p)| {
                div()
                    .flex_shrink_0()
                    .when(i == 0, |d| d.min_w(px(150.)))
                    .text_size(px(11.))
                    .text_color(t.muted_fg)
                    .whitespace_nowrap()
                    .child(p)
            }))
    }
}

fn rgb_hsla(c: [u8; 3]) -> Hsla {
    Hsla::from(gpui_kit::Rgba { r: f32::from(c[0]) / 255.0, g: f32::from(c[1]) / 255.0, b: f32::from(c[2]) / 255.0, a: 1.0 })
}

/// Legends of colour-by-column and aggregation layers, bottom-left.
fn legend_overlay(t: &Theme, legends: &[Legend]) -> AnyElement {
    v_flex()
        .absolute()
        .left(px(8.))
        .bottom(px(8.))
        .gap_1()
        .children(legends.iter().map(|l| {
            let body = match &l.body {
                LegendBody::Classes(entries) => v_flex()
                    .gap(px(3.))
                    .children(entries.iter().map(|(c, label)| {
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().size(px(10.)).rounded(px(2.)).flex_shrink_0().bg(rgb_hsla(*c)))
                            .child(
                                div().text_size(px(11.)).text_color(t.fg).whitespace_nowrap().truncate().child(label.clone()),
                            )
                    }))
                    .into_any_element(),
                LegendBody::Gradient { colors, low, high } => {
                    let n = colors.len().max(1);
                    v_flex()
                        .gap(px(2.))
                        .child(h_flex().w(px(150.)).h(px(8.)).rounded(px(2.)).overflow_hidden().children(
                            colors.iter().map(|c| div().h_full().flex_1().bg(rgb_hsla(*c))).take(n),
                        ))
                        .child(
                            h_flex()
                                .w(px(150.))
                                .justify_between()
                                .child(muted_text(t, low.clone()))
                                .child(muted_text(t, high.clone())),
                        )
                        .into_any_element()
                }
            };
            v_flex()
                .gap_1()
                .p_2()
                .max_w(px(220.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border)
                .bg(t.popover.opacity(0.94))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.fg)
                        .truncate()
                        .child(l.title.clone()),
                )
                .child(body)
        }))
        .into_any_element()
}

const CARD_W: f64 = 260.0;

/// Estimated rendered card height, for placing it before it has been measured.
fn card_height(core: &Core, id: usize) -> f64 {
    let src = &core.source[core.prepared.features[id].src];
    let rows = src.properties.len().min(crate::props::MAX_ROWS);
    let more = usize::from(src.properties.len() > crate::props::MAX_ROWS);
    let height = usize::from(globe_height_inspection(core, id).is_some());
    60.0 + 17.0 * (rows + more + height) as f64 + if rows > 0 { 8.0 } else { 0.0 }
}

fn metre_choice_label(name: &str, provenance: Option<GeometryHeight>) -> Option<String> {
    match provenance {
        Some(GeometryHeight::RawZ) => None,
        Some(GeometryHeight::EllipsoidalMetres) => Some(name.to_owned()),
        None => Some(format!("{name} (assume metres)")),
    }
}

fn globe_height_inspection(core: &Core, id: usize) -> Option<String> {
    use crate::globe::Elevation;
    if !core.globe.active {
        return None;
    }
    let feature = &core.prepared.features[id];
    let mode = core.globe.elevation.get(feature.layer)?;
    let i = mode.column()?;
    let layer = core.layers.get(feature.layer)?;
    let col = layer.columns.get(i)?;
    if matches!(mode, Elevation::Altitude(_, _)) && !layer.permits_metric_height(i) {
        return None;
    }
    let value = core.source[feature.src].values.get(i);
    let number = value.filter(|v| v.num().is_some()).and_then(|v| v.text());
    Some(match (mode, number) {
        (Elevation::Altitude(_, _), Some(n)) => {
            let note = if layer.geometry_height(i).is_some() { "ellipsoidal" } else { "assumed metres" };
            format!("Height · {col}: {n} m ({note})")
        }
        (Elevation::Bars(_), Some(n)) => format!("Bar · {col}: {n}"),
        (_, None) => format!("Height · {col}: no numeric value"),
        (Elevation::Surface, _) => return None,
    })
}

impl Render for MapPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let surface = data_surface(cx);
        let t = Theme {
            bg: surface,
            fg: theme.foreground,
            muted_fg: theme.muted_foreground,
            border: theme.border,
            popover: theme.popover,
            hover: theme.list_hover,
            accent: theme.primary,
            warning: theme.warning,
        };
        let colors = Colors {
            bg: surface,
            fg: theme.foreground,
            placeholder: surface.blend(theme.foreground.opacity(0.035)),
            accent: theme.primary,
            dark: theme.is_dark(),
        };
        let _ = window;
        let basemap = current_basemap(cx);
        self.core.borrow_mut().apply_basemap(&basemap);
        self.core.borrow_mut().set_defaults(map_defaults(Settings::get(cx)));

        let empty = self.core.borrow().is_empty();
        let size = self.core.borrow().camera.size();

        let root = v_flex()
            .id("theta-map")
            .size_full()
            .bg(t.bg)
            .key_context(if self.layers_open { "ThetaMap LayersPanel" } else { "ThetaMap" })
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.key_down(ev, cx)))
            .child(self.toolbar(&t, cx));

        if empty {
            return root
                .child(div().flex_1().child(
                    EmptyState::new(IconName::MapPinOff, "No geometry in this result").description(
                        "Run a query that returns a geometry or geography column (PostGIS, MySQL spatial) or WKT/GeoJSON text.",
                    ),
                ))
                .into_any_element();
        }

        let core = self.core.clone();
        let entity = cx.entity().downgrade();
        let surface = canvas(
            move |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                let origin = [f64::from(bounds.origin.x), f64::from(bounds.origin.y)];
                let sz = [f64::from(bounds.size.width), f64::from(bounds.size.height)];
                {
                    let mut c = core.borrow_mut();
                    if sz[0] > 1.0 && sz[1] > 1.0 {
                        if c.camera.size() != sz {
                            c.camera.set_size(sz);
                        }
                        if c.pending_fit {
                            c.pending_fit = false;
                            c.camera = c.fit_camera(false, sz);
                        }
                        c.size_known = true;
                    }
                    let more = c.step_anim(Instant::now());
                    let grid_before = c.grid_shown;
                    let updating_before = c.ls.tiles_missing > 0 || c.agg_pending();
                    let started = Instant::now();
                    let before_thinning = c.globe.thinned;
                    if c.globe.active {
                        // Use the same camera radius for draw, pick, drag and pointer coordinates.
                        let c = &mut *c;
                        c.globe.reserve_height_room(&c.layers);
                        crate::globe_scene::paint_globe(c, bounds, &colors, window);
                    } else {
                        paint_map(&mut c, bounds, &colors, window, cx);
                    }
                    if c.globe.active && c.globe.thinned != before_thinning {
                        window.request_animation_frame();
                    }
                    let ms = started.elapsed().as_secs_f64() * 1000.0;
                    c.paint_stats = (c.paint_stats.0 + 1, c.paint_stats.1 + ms, c.paint_stats.2.max(ms));
                    // Labels are rendered before paint from `grid_shown`; one more frame fixes them.
                    // The "Updating layers" chip is rendered from the previous paint's state: one more
                    // frame when that changed keeps it from lingering after the work is done.
                    let updating = c.ls.tiles_missing > 0 || c.agg_pending();
                    if more || c.grid_shown != grid_before || updating != updating_before {
                        window.request_animation_frame();
                    }
                    let cursor = if c.measuring {
                        CursorStyle::Crosshair
                    } else if c.drag.as_ref().is_some_and(|d| d.travel > CLICK_SLOP) {
                        CursorStyle::ClosedHand
                    } else if c.hover.is_some() || (!c.globe.active && c.pointer.is_some_and(|p| c.cluster_under(p).is_some())) {
                        CursorStyle::PointingHand
                    } else {
                        CursorStyle::OpenHand
                    };
                    window.set_cursor_style(cursor, &hitbox);
                }
                let (e, hb) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && hb.is_hovered(window) {
                        e.update(cx, |this, cx| this.mouse_down(ev, origin, window, cx)).ok();
                    }
                });
                let (e, hb) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        let hovered = hb.is_hovered(window);
                        e.update(cx, |this, cx| this.mouse_move(ev, origin, hovered, cx)).ok();
                    }
                });
                let e = entity.clone();
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        e.update(cx, |this, cx| this.mouse_up(ev, origin, cx)).ok();
                    }
                });
                let (e, hb) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && hb.should_handle_scroll(window) {
                        e.update(cx, |this, cx| this.scroll(ev, origin, cx)).ok();
                    }
                });
                let (e, hb) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &PinchEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && hb.should_handle_scroll(window) {
                        e.update(cx, |this, cx| this.pinch(ev, origin, cx)).ok();
                    }
                });
            },
        )
        .size_full();

        let overlays = self.overlays(&t, size, cx);
        root.child(
            div()
                .id("map-area")
                .flex_1()
                .min_h_0()
                .relative()
                .overflow_hidden()
                .child(surface)
                .children(overlays),
        )
        .child(self.status_bar(&t))
        .into_any_element()
    }
}

#[allow(dead_code)]
fn _unused(_: (f64, f64)) -> Coord {
    world_to_lon_lat(lon_lat_to_world([0.0, 0.0]))
}

/// Marker so the key bindings are installed once per `App`.
struct BindingsInstalled;
impl gpui_kit::Global for BindingsInstalled {}

/// gpui-kit's `Root` binds Tab and Shift-Tab (focus traversal) on an ancestor context, and GPUI
/// dispatches key bindings before key-down listeners. While the Layers panel is open a `NoAction`
/// binding in the map's deeper `LayersPanel` context lets those keys reach the panel instead;
/// with the panel closed Tab still leaves the map as everywhere else.
fn ensure_bindings(cx: &mut App) {
    if cx.has_global::<BindingsInstalled>() {
        return;
    }
    cx.set_global(BindingsInstalled);
    cx.bind_keys([
        gpui_kit::KeyBinding::new("tab", gpui_kit::NoAction, Some("LayersPanel")),
        gpui_kit::KeyBinding::new("shift-tab", gpui_kit::NoAction, Some("LayersPanel")),
    ]);
}

#[cfg(test)]
mod height_tests {
    use super::*;
    use crate::globe::{AltitudeScale, Elevation};

    #[test]
    fn metre_menu_and_inspector_follow_typed_provenance_not_the_label() {
        assert_eq!(metre_choice_label("Raw field (2)", Some(GeometryHeight::RawZ)), None);
        assert_eq!(
            metre_choice_label("Geometry Z (source units)", None).as_deref(),
            Some("Geometry Z (source units) (assume metres)"),
        );
        assert_eq!(
            metre_choice_label("Geometry altitude (m) (2)", Some(GeometryHeight::EllipsoidalMetres)).as_deref(),
            Some("Geometry altitude (m) (2)"),
        );
        let mut layer = MapLayer::new("geom", vec!["ordinary".into()]);
        layer.push_geometry_height("synthetic (2)".into(), GeometryHeight::RawZ);
        let source = MapFeature {
            feature: Feature::new(Geometry::Point(Some([151.7, -32.9])), Some(7843)),
            row: 0, label: None, properties: vec![],
            values: vec![crate::MapValue::Num(82.0), crate::MapValue::Num(7.0)], layer: 0,
        };
        let mut core = Core::new(String::new());
        core.set_features(vec![layer], vec![source]);
        core.globe.active = true;
        core.globe.elevation[0] = Elevation::Altitude(1, AltitudeScale::Actual);
        assert_eq!(globe_height_inspection(&core, 0), None);
        core.globe.elevation[0] = Elevation::Bars(1);
        assert_eq!(globe_height_inspection(&core, 0).as_deref(), Some("Bar · synthetic (2): 7"));
        core.globe.elevation[0] = Elevation::Altitude(0, AltitudeScale::Actual);
        assert_eq!(globe_height_inspection(&core, 0).as_deref(), Some("Height · ordinary: 82 m (assumed metres)"));
    }
}
