//! Real-window tile navigation benchmark. Supply a basemap via THETA_TILE_URL_OVERRIDE
//! and a longitude/latitude inside its coverage as the two command-line arguments.
//! The frame interval includes compositor pacing; paint time measures CPU submission.
use gpui_kit::{
    App, AppContext as _, Bounds, Entity, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, Window, WindowBounds, WindowOptions, point, px, size,
};
use std::{sync::Arc, time::Instant};
use theta_geo::{Feature, Geometry};
use theta_map_view::{MapFeature, MapLayer, MapPanel};

const PHASES: [&str; 6] = ["flat-idle", "flat-pan", "flat-zoom", "globe-idle", "globe-pan", "globe-zoom"];

struct Run {
    map: Entity<MapPanel>,
    started: Instant,
    last: Instant,
    first_paint: Option<Instant>,
    first_tile: Option<f64>,
    phase: usize,
    frame: usize,
    intervals: Vec<f64>,
    paint: Vec<f64>,
    blank: usize,
    drag_start: Option<[f64; 2]>,
    continuous_pan: bool,
    pointer_drag: bool,
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

impl Run {
    fn next(mut self, window: &mut Window, cx: &mut App) {
        let now = Instant::now();
        let map = self.map.read(cx);
        let stats = map.take_layer_perf();
        let (paints, ms, _) = map.take_paint_stats();
        assert_eq!(stats.basemap_failures, 0, "tile source failed");
        let since_start = now.duration_since(self.started).as_secs_f64();
        if paints > 0 && self.first_paint.is_none() {
            self.first_paint = Some(now);
            println!(
                "first canvas {:.1} ms, scale={} viewport={:?}",
                since_start * 1000.,
                window.scale_factor(),
                window.viewport_size()
            );
        }
        if stats.basemap_draws > 0 && self.first_tile.is_none() {
            self.first_tile = Some(since_start);
            println!(
                "first tile {:.1} ms, {:.1} ms after first canvas",
                since_start * 1000.,
                now.duration_since(self.first_paint.unwrap_or(now)).as_secs_f64() * 1000.
            );
        }
        if self.first_tile.is_none() {
            assert!(since_start < 60., "no basemap coverage within 60 seconds");
        } else {
            if self.frame >= 15 {
                self.intervals.push((now - self.last).as_secs_f64() * 1000.);
                if paints > 0 {
                    self.paint.push(ms);
                }
                self.blank += usize::from(stats.basemap_draws == 0);
                assert_eq!(stats.globe, self.phase >= 3);
            }
            if self.pointer_drag && matches!(self.phase, 1 | 4) {
                let size = window.viewport_size();
                let step = (self.frame.saturating_sub(15) % 24) as i32;
                let x = (12 - (step - 12).abs()) as f32 * 5.;
                let position = point(size.width * 0.5 + px(x), size.height * 0.5);
                let button = MouseButton::Left;
                let modifiers = Default::default();
                if self.frame == 27 {
                    assert_ne!(self.drag_start, Some(stats.camera_center), "drag did not move the camera");
                }
                if self.frame == 15 {
                    self.drag_start = Some(stats.camera_center);
                    window.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            position,
                            button,
                            modifiers,
                            click_count: 1,
                            first_mouse: false,
                        }),
                        cx,
                    );
                } else if self.frame == 55 {
                    window.dispatch_event(
                        PlatformInput::MouseUp(MouseUpEvent { position, button, modifiers, click_count: 1 }),
                        cx,
                    );
                } else if self.frame > 15 {
                    window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position,
                            pressed_button: Some(button),
                            modifiers,
                        }),
                        cx,
                    );
                }
            }
            if self.frame == 55 {
                assert!(!self.paint.is_empty(), "no canvases painted");
                let cpu = median(&mut self.paint);
                let cadence = median(&mut self.intervals);
                let p95 = self.intervals[self.intervals.len() * 95 / 100];
                println!(
                    "{} paint_ms={cpu:.3} interval_ms={cadence:.2} p95_ms={p95:.2} blank={}/{}",
                    PHASES[self.phase],
                    self.blank,
                    self.intervals.len()
                );
                self.phase += 1;
                if self.phase == PHASES.len() {
                    cx.quit();
                    return;
                }
                self.frame = 0;
                self.paint.clear();
                self.intervals.clear();
                self.blank = 0;
                if self.phase == 3 {
                    window.dispatch_keystroke(Keystroke::parse("g").unwrap(), cx);
                }
            }
            let sweep = self.continuous_pan && matches!(self.phase, 1 | 4);
            if self.frame >= 15 && (sweep || self.frame % 4 == 0) {
                let forward = if sweep { self.frame / 12 % 2 == 0 } else { self.frame / 8 % 2 == 0 };
                let key = match self.phase {
                    1 | 4 if !self.pointer_drag => Some(if forward { "left" } else { "right" }),
                    2 | 5 => Some(if forward { "=" } else { "-" }),
                    _ => None,
                };
                if let Some(key) = key {
                    window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
                }
            }
            self.frame += 1;
        }
        self.last = now;
        window.refresh();
        window.on_next_frame(move |win, app| self.next(win, app));
    }
}

fn main() {
    assert!(std::env::var_os("THETA_TILE_URL_OVERRIDE").is_some(), "supply a tile source");
    let coords: Vec<f64> = std::env::args().skip(1).map(|s| s.parse().expect("numeric coordinate")).collect();
    let [lon, lat] = coords[..] else { panic!("expected longitude and latitude") };
    theta_ui::application().run(move |cx| {
        theta_ui::init(cx);
        let dimensions = std::env::var("THETA_BENCH_SIZE")
            .ok()
            .map(|s| {
                let (w, h) = s.split_once('x').expect("WIDTHxHEIGHT");
                (w.parse().expect("width"), h.parse().expect("height"))
            })
            .unwrap_or((900., 640.));
        let bounds = Bounds::centered(None, size(px(dimensions.0), px(dimensions.1)), cx);
        gpui_kit::open_window(
            WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() },
            cx,
            move |window, cx| {
                if let Some(gpu) = window.gpu_specs() {
                    println!(
                        "device={} software={} scale={} viewport={:?}",
                        gpu.device_name,
                        gpu.is_software_emulated,
                        window.scale_factor(),
                        window.viewport_size()
                    );
                }
                let map = cx.new(|cx| MapPanel::new(window, cx));
                let features = [-0.04, 0.04]
                    .into_iter()
                    .enumerate()
                    .map(|(row, dx)| MapFeature {
                        feature: Feature::new(Geometry::Point(Some([lon + dx, lat])), Some(4326)),
                        row,
                        layer: 0,
                        properties: vec![],
                        values: vec![],
                        label: None,
                    })
                    .collect();
                map.update(cx, |m, cx| {
                    m.set_features(vec![MapLayer::new("benchmark", vec![])], Arc::new(features), window, cx)
                });
                window.focus(&map.read(cx).focus_handle(cx), cx);
                let now = Instant::now();
                let run = Run {
                    map: map.clone(),
                    started: now,
                    last: now,
                    first_paint: None,
                    first_tile: None,
                    phase: 0,
                    frame: 0,
                    intervals: vec![],
                    paint: vec![],
                    blank: 0,
                    drag_start: None,
                    pointer_drag: std::env::var_os("THETA_BENCH_POINTER_DRAG").is_some(),
                    continuous_pan: std::env::var_os("THETA_BENCH_CONTINUOUS_PAN").is_some(),
                };
                window.on_next_frame(move |w, c| run.next(w, c));
                map
            },
        )
        .expect("benchmark window");
    });
}
