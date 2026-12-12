//! The Chart tab: a chart of the active result, drawn with GPUI's own painting primitives.
//!
//! All decisions (which columns by default, grouping and aggregation, bucketing, ticks, scales, hit
//! testing, the readout text) are in `theta-chart`, tested without a window. This file owns the controls,
//! turns a [`theta_chart::Layout`] into quads, paths and shaped text, and forwards the pointer and the
//! keyboard to the layout's hit testing.
//!
//! **Why not an existing chart widget.** `gpui-component` ships one, but its axes, legends and hover
//! behaviour are fixed, it has no notion of aggregation or bucketing, and it would put the numbers on screen
//! where nothing here could test them; the plan view and the map already paint with `canvas`, so the chart
//! does too.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, BorderStyle, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseMoveEvent, ParentElement as _, PathBuilder,
    Pixels, Render, SharedString, Styled as _, Subscription, Task, TextAlign, TextRun, Window, canvas, div,
    fill, point, px, quad, size,
};
use std::cell::{Cell, RefCell};
use std::f64::consts::FRAC_PI_2;
use std::rc::Rc;
use std::sync::Arc;
use theta_chart::layout::{Rect, XScale};
use theta_chart::spec::{is_numeric, is_plottable};
use theta_chart::{
    Aggregate, Bins, ChartData, ChartKind, ChartSpec, Distribution, Layout, Readout, Target, build_with_bins,
    suggest,
};
use theta_core::ResultSet;
use theta_ui::{CHROME_TEXT_SIZE, EmptyState};

const NONE: &str = "None";

pub struct ChartPanel {
    result: Option<Arc<ResultSet>>,
    spec: Option<ChartSpec>,
    data: Result<Arc<ChartData>, String>,
    analysis: Option<Task<()>>,
    revision: u64,
    summary_copied: bool,
    metric: Option<usize>,
    box_group: Option<usize>,
    bins: Bins,
    metric_select: Entity<SelectState<Vec<String>>>,
    bins_select: Entity<SelectState<Vec<String>>>,
    group_select: Entity<SelectState<Vec<String>>>,
    x_select: Entity<SelectState<Vec<String>>>,
    series_select: Entity<SelectState<Vec<String>>>,
    agg_select: Entity<SelectState<Vec<String>>>,
    /// Layout stays warm across pointer movement. Only a new chart or plot size invalidates it.
    plot_bounds: Rc<Cell<Bounds<Pixels>>>,
    painted_layout: Rc<RefCell<Option<(f64, f64, Layout)>>>,
    hover: Option<Target>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl ChartPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let select = |cx: &mut Context<Self>, window: &mut Window, items: Vec<String>| {
            cx.new(|cx| SelectState::new(items, Some(IndexPath::new(0)), window, cx))
        };
        let x_select = select(cx, window, Vec::new());
        let series_select = select(cx, window, vec![NONE.to_string()]);
        let agg_select = select(cx, window, Aggregate::ALL.iter().map(|a| a.label().to_string()).collect());
        let metric_select = select(cx, window, Vec::new());
        let bins_select = select(cx, window, Bins::ALL.iter().map(|b| b.label().to_string()).collect());
        let group_select = select(cx, window, vec![NONE.to_string()]);
        let subs = vec![
            cx.subscribe_in(
                &group_select,
                window,
                |this: &mut Self, _, _: &SelectEvent<Vec<String>>, _, cx| {
                    let at = this.group_select.read(cx).selected_index(cx).and_then(|i| i.row.checked_sub(1));
                    this.box_group = this.result.as_ref().and_then(|rs| this.plottable_column(rs, at?));
                    this.rebuild(cx)
                },
            ),
            cx.subscribe_in(
                &metric_select,
                window,
                |this: &mut Self, _, _: &SelectEvent<Vec<String>>, _, cx| {
                    let at = this.metric_select.read(cx).selected_index(cx).map(|i| i.row);
                    this.metric = this.result.as_ref().and_then(|rs| {
                        rs.columns.iter().enumerate().filter(|(_, c)| is_numeric(c)).nth(at?).map(|(i, _)| i)
                    });
                    this.rebuild(cx);
                },
            ),
            cx.subscribe_in(
                &bins_select,
                window,
                |this: &mut Self, _, _: &SelectEvent<Vec<String>>, _, cx| {
                    this.bins = this
                        .bins_select
                        .read(cx)
                        .selected_index(cx)
                        .and_then(|i| Bins::ALL.get(i.row))
                        .copied()
                        .unwrap_or_default();
                    this.rebuild(cx);
                },
            ),
            cx.subscribe_in(&x_select, window, |this: &mut Self, _, _: &SelectEvent<Vec<String>>, _, cx| {
                this.controls_changed(cx)
            }),
            cx.subscribe_in(
                &series_select,
                window,
                |this: &mut Self, _, _: &SelectEvent<Vec<String>>, _, cx| this.controls_changed(cx),
            ),
            cx.subscribe_in(
                &agg_select,
                window,
                |this: &mut Self, _, _: &SelectEvent<Vec<String>>, _, cx| this.controls_changed(cx),
            ),
        ];
        Self {
            result: None,
            spec: None,
            data: Err(String::new()),
            analysis: None,
            revision: 0,
            summary_copied: false,
            metric: None,
            box_group: None,
            bins: Bins::Auto,
            metric_select,
            bins_select,
            group_select,
            x_select,
            series_select,
            agg_select,
            plot_bounds: Rc::new(Cell::new(Bounds::default())),
            painted_layout: Rc::new(RefCell::new(None)),
            hover: None,
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.result = None;
        self.spec = None;
        self.analysis = None;
        self.revision = self.revision.wrapping_add(1);
        self.painted_layout.borrow_mut().take();
        self.data = Err(String::new());
        self.hover = None;
        cx.notify();
    }

    /// Show `rs`. The same result again (switching tabs back and forth) keeps the user's choices.
    pub fn set_result(&mut self, rs: Arc<ResultSet>, window: &mut Window, cx: &mut Context<Self>) {
        if self.result.as_ref().is_some_and(|r| Arc::ptr_eq(r, &rs)) {
            return;
        }
        self.result = Some(rs.clone());
        self.spec = suggest(&rs);
        self.bins = Bins::Auto;
        self.box_group = None;
        self.hover = None;
        let numeric: Vec<_> = rs.columns.iter().enumerate().filter(|(_, c)| is_numeric(c)).collect();
        let preferred = self.spec.as_ref().map(|s| if s.kind.is_distribution() { s.x } else { s.ys[0] });
        let metric_at = numeric.iter().position(|(i, _)| Some(*i) == preferred).unwrap_or(0);
        self.metric = numeric.get(metric_at).map(|(i, _)| *i);
        self.metric_select.update(cx, |s, cx| {
            s.set_items(numeric.iter().map(|(_, c)| c.name.clone()).collect(), window, cx);
            s.set_selected_index(self.metric.map(|_| IndexPath::new(metric_at)), window, cx);
        });
        self.bins_select.update(cx, |s, cx| s.set_selected_index(Some(IndexPath::new(0)), window, cx));
        let x_items: Vec<String> =
            rs.columns.iter().filter(|c| is_plottable(c)).map(|c| c.name.clone()).collect();
        let mut series_items = vec![NONE.to_string()];
        series_items.extend(x_items.iter().cloned());
        let (x_at, s_at, a_at) = match &self.spec {
            Some(s) => (
                self.plottable_position(&rs, s.x).unwrap_or(0),
                s.series.and_then(|c| self.plottable_position(&rs, c)).map_or(0, |i| i + 1),
                Aggregate::ALL.iter().position(|a| *a == s.aggregate).unwrap_or(0),
            ),
            None => (0, 0, 0),
        };
        self.x_select.update(cx, |s, cx| {
            s.set_items(x_items, window, cx);
            s.set_selected_index(Some(IndexPath::new(x_at)), window, cx);
        });
        self.group_select.update(cx, |s, cx| {
            s.set_items(series_items.clone(), window, cx);
            s.set_selected_index(Some(IndexPath::new(0)), window, cx);
        });
        self.series_select.update(cx, |s, cx| {
            s.set_items(series_items, window, cx);
            s.set_selected_index(Some(IndexPath::new(s_at)), window, cx);
        });
        self.agg_select.update(cx, |s, cx| s.set_selected_index(Some(IndexPath::new(a_at)), window, cx));
        self.rebuild(cx);
    }

    /// Position of column `col` among the plottable columns (the order of the X and series dropdowns).
    fn plottable_position(&self, rs: &ResultSet, col: usize) -> Option<usize> {
        rs.columns.iter().enumerate().filter(|(_, c)| is_plottable(c)).position(|(i, _)| i == col)
    }

    fn plottable_column(&self, rs: &ResultSet, position: usize) -> Option<usize> {
        rs.columns.iter().enumerate().filter(|(_, c)| is_plottable(c)).nth(position).map(|(i, _)| i)
    }

    /// The dropdowns changed: read them back into the spec.
    fn controls_changed(&mut self, cx: &mut Context<Self>) {
        let Some(rs) = self.result.clone() else { return };
        let x = self.x_select.read(cx).selected_index(cx).and_then(|i| self.plottable_column(&rs, i.row));
        // Row 0 of the series dropdown is "None"; the columns follow it.
        let series = self
            .series_select
            .read(cx)
            .selected_index(cx)
            .and_then(|i| i.row.checked_sub(1))
            .and_then(|p| self.plottable_column(&rs, p));
        let agg = self
            .agg_select
            .read(cx)
            .selected_index(cx)
            .map(|i| Aggregate::ALL[i.row.min(Aggregate::ALL.len() - 1)]);
        let Some(spec) = self.spec.as_mut() else { return };
        if let Some(x) = x {
            spec.x = x;
        }
        spec.series = series;
        if let Some(a) = agg {
            spec.aggregate = a;
        }
        self.rebuild(cx);
    }

    fn set_kind(&mut self, kind: ChartKind, cx: &mut Context<Self>) {
        if kind.is_distribution() && self.metric.is_none() {
            return;
        }
        if let Some(s) = self.spec.as_mut() {
            s.kind = kind;
            self.rebuild(cx);
        }
    }

    fn toggle_y(&mut self, col: usize, cx: &mut Context<Self>) {
        let Some(s) = self.spec.as_mut() else { return };
        if let Some(i) = s.ys.iter().position(|&c| c == col) {
            // The last one stays: a chart with no Y is not a chart.
            if s.ys.len() > 1 {
                s.ys.remove(i);
            }
        } else {
            s.ys.push(col);
            s.ys.sort_unstable();
        }
        self.rebuild(cx);
    }

    fn cycle_aggregate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.spec.as_mut() else { return };
        let at = Aggregate::ALL.iter().position(|a| *a == s.aggregate).unwrap_or(0);
        s.aggregate = Aggregate::ALL[(at + 1) % Aggregate::ALL.len()];
        let at = (at + 1) % Aggregate::ALL.len();
        self.agg_select.update(cx, |sel, cx| sel.set_selected_index(Some(IndexPath::new(at)), window, cx));
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.hover = None;
        self.summary_copied = false;
        self.painted_layout.borrow_mut().take();
        self.analysis = None;
        self.revision = self.revision.wrapping_add(1);
        let (Some(rs), Some(mut spec)) = (self.result.clone(), self.spec.clone()) else {
            self.data =
                Err("Nothing in this result can be charted: it has no text, date or number column.".into());
            cx.notify();
            return;
        };
        if spec.kind.is_distribution() {
            let Some(metric) = self.metric else {
                self.data = Err("Choose a numeric value column.".into());
                cx.notify();
                return;
            };
            spec.x = metric;
            spec.series = if spec.kind == ChartKind::BoxPlot { self.box_group } else { None };
        }
        let bins = self.bins;
        if rs.rows.len() <= 10_000 {
            self.data = build_with_bins(&rs, &spec, bins).map(Arc::new).map_err(|e| e.to_string());
        } else {
            self.data = Err(format!("Charting {} result rows…", rs.rows.len()));
            let revision = self.revision;
            self.analysis = Some(cx.spawn(async move |view, cx| {
                let data = cx
                    .background_spawn(async move { build_with_bins(&rs, &spec, bins) })
                    .await
                    .map(Arc::new)
                    .map_err(|e| e.to_string());
                let _ = view.update(cx, |view, cx| {
                    if view.revision == revision {
                        view.data = data;
                        cx.notify();
                    }
                });
            }));
        }
        cx.notify();
    }

    fn on_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let b = self.plot_bounds.get();
        let (x, y) = (
            f64::from(f32::from(ev.position.x - b.origin.x)),
            f64::from(f32::from(ev.position.y - b.origin.y)),
        );
        let hit = self
            .painted_layout
            .borrow()
            .as_ref()
            .and_then(|(_, _, layout)| self.data.as_ref().ok().and_then(|d| layout.hit(d, x, y)));
        if hit != self.hover {
            self.hover = hit;
            cx.notify();
        }
    }

    /// Arrow keys walk the points: left / right along the series, up / down across series.
    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = ev.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        let key = ev.keystroke.key.as_str();
        if key == "escape" {
            // First the readout, then the chart: a second Escape hands the keyboard back.
            if self.hover.take().is_some() {
                cx.notify();
            } else {
                cx.emit(ChartEvent::Leave);
            }
            cx.stop_propagation();
            return;
        }
        let kind = match key {
            "1" => Some(ChartKind::Bar),
            "2" => Some(ChartKind::Line),
            "3" => Some(ChartKind::Area),
            "4" => Some(ChartKind::Scatter),
            "5" => Some(ChartKind::Pie),
            "6" => Some(ChartKind::Histogram),
            "7" => Some(ChartKind::BoxPlot),
            _ => None,
        };
        if let Some(k) = kind {
            self.set_kind(k, cx);
            cx.stop_propagation();
            return;
        }
        let Ok(data) = &self.data else {
            return;
        };
        if key == "a" && !m.shift && !data.kind.is_distribution() {
            self.cycle_aggregate(window, cx);
            cx.stop_propagation();
            return;
        }
        let (dp, ds): (isize, isize) = match key {
            "left" | "h" => (-1, 0),
            "right" | "l" => (1, 0),
            "up" | "k" => (0, -1),
            "down" | "j" => (0, 1),
            _ => return,
        };
        let cur = self.hover.unwrap_or(Target { series: 0, point: 0 });
        let series = (cur.series as isize + ds).clamp(0, data.series.len() as isize - 1) as usize;
        let n = data.series[series].points.len();
        if n == 0 {
            return;
        }
        let point = if self.hover.is_none() {
            0
        } else {
            (cur.point as isize + dp).clamp(0, n as isize - 1) as usize
        };
        // Moving to another series keeps the x: the nearest point by x position.
        let point = if ds != 0 {
            let x = data.series[cur.series].points.get(cur.point).map_or(0.0, |p| p.x);
            data.series[series]
                .points
                .iter()
                .enumerate()
                .min_by(|a, b| (a.1.x - x).abs().total_cmp(&(b.1.x - x).abs()))
                .map_or(0, |(i, _)| i)
        } else {
            point
        };
        self.hover = Some(Target { series, point });
        cx.notify();
        cx.stop_propagation();
    }
}

/// One colour per series, from the theme's own hues so a theme change recolours the chart.
fn palette(cx: &gpui_kit::App) -> Vec<Hsla> {
    let t = cx.theme();
    vec![t.blue, t.green, t.yellow, t.magenta, t.cyan, t.red]
}

fn series_color(colors: &[Hsla], i: usize) -> Hsla {
    colors[i % colors.len()]
}

fn shape(
    window: &mut Window,
    text: &str,
    size: Pixels,
    color: Hsla,
    font: &gpui_kit::Font,
) -> gpui_kit::ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None)
}

struct Style {
    fg: Hsla,
    muted: Hsla,
    grid: Hsla,
    axis: Hsla,
    panel: Hsla,
    border: Hsla,
    colors: Vec<Hsla>,
    font: gpui_kit::Font,
}

const LINE_H: f32 = 14.0;

/// Paint `data` into `bounds` according to `layout`.
fn paint_chart(
    window: &mut Window,
    cx: &mut gpui_kit::App,
    bounds: Bounds<Pixels>,
    data: &ChartData,
    layout: &Layout,
    hover: Option<Target>,
    st: &Style,
) {
    let at = |x: f64, y: f64| bounds.origin + point(px(x as f32), px(y as f32));
    let rect = |r: Rect| Bounds { origin: at(r.x, r.y), size: size(px(r.w as f32), px(r.h as f32)) };
    let label_size = px(11.0);
    let stroke = |window: &mut Window, pts: &[(f64, f64)], width: f32, color: Hsla| {
        let Some(first) = pts.first() else { return };
        let mut b = PathBuilder::stroke(px(width));
        b.move_to(at(first.0, first.1));
        for p in &pts[1..] {
            b.line_to(at(p.0, p.1));
        }
        if let Ok(path) = b.build() {
            window.paint_path(path, color);
        }
    };
    let text = |window: &mut Window, cx: &mut gpui_kit::App, s: &str, x: f64, y: f64, color: Hsla| -> f64 {
        let line = shape(window, s, label_size, color, &st.font);
        let w = f64::from(f32::from(line.width));
        let _ = line.paint(at(x, y), px(LINE_H), TextAlign::Left, None, window, cx);
        w
    };
    let measure = |window: &mut Window, s: &str| {
        f64::from(f32::from(shape(window, s, label_size, st.fg, &st.font).width))
    };
    let p = layout.plot;
    let readout = hover.and_then(|t| layout.readout(data, t));

    if data.kind == ChartKind::Pie {
        paint_pie(window, cx, bounds, layout, hover, st, &text, &measure);
    } else {
        if let Some(t) = hover {
            let highlight = match (&layout.x, &data.distribution, data.kind) {
                (XScale::Band(b), _, ChartKind::Bar | ChartKind::BoxPlot) => {
                    let i = data.series[t.series].points[t.point].x as usize;
                    Some((b.start(i), b.width()))
                }
                (_, Some(Distribution::Histogram(edges)), _) => {
                    layout.histogram_rect(edges, t.point, &data.series[0].points[t.point]).map(|r| (r.x, r.w))
                }
                _ => None,
            };
            if let Some((x, w)) = highlight {
                window.paint_quad(fill(rect(Rect { x, y: p.y, w, h: p.h }), st.grid.opacity(0.45)));
            }
        }
        for t in &layout.y_ticks {
            stroke(window, &[(p.x, t.at), (p.x + p.w, t.at)], 1.0, st.grid);
            let label = fit_label(window, &t.label, p.x - 12.0, &measure);
            let w = measure(window, &label);
            text(window, cx, &label, p.x - 8.0 - w, t.at - 7.0, st.muted);
        }
        stroke(window, &[(p.x, p.y + p.h), (p.x + p.w, p.y + p.h)], 1.0, st.axis);
        stroke(window, &[(p.x, p.y), (p.x, p.y + p.h)], 1.0, st.axis);
        if layout.baseline < p.y + p.h - 1.0 {
            stroke(window, &[(p.x, layout.baseline), (p.x + p.w, layout.baseline)], 1.0, st.axis);
        }
        // x labels, dropping any that would touch the previous one.
        let mut last_end = f64::NEG_INFINITY;
        for t in &layout.x_ticks {
            // Database category names are unbounded. Fit the label before positioning it.
            let label = fit_label(window, &t.label, (p.w / 2.0).clamp(30.0, 150.0), &measure);
            let w = measure(window, &label);
            let min = (p.x - 24.0).max(0.0);
            let max = (p.x + p.w + 12.0 - w).max(min);
            let x = (t.at - w / 2.0).clamp(min, max);
            if x < last_end + 10.0 {
                continue;
            }
            last_end = x + w;
            stroke(window, &[(t.at, p.y + p.h), (t.at, p.y + p.h + 4.0)], 1.0, st.axis);
            text(window, cx, &label, x, p.y + p.h + 8.0, st.muted);
        }

        let n = data.series.len();
        match data.kind {
            ChartKind::Bar => {
                for (si, s) in data.series.iter().enumerate() {
                    let color = series_color(&st.colors, si);
                    for pt in &s.points {
                        let r = layout.bar_rect(si, n, pt);
                        let hot =
                            hover.is_some_and(|t| t.series == si && data.series[si].points[t.point] == *pt);
                        window.paint_quad(quad(
                            rect(r),
                            px(2.),
                            color.opacity(if hot { 1.0 } else { 0.85 }),
                            px(0.),
                            color,
                            BorderStyle::Solid,
                        ));
                    }
                }
            }
            ChartKind::Line | ChartKind::Area => {
                for (si, s) in data.series.iter().enumerate() {
                    let color = series_color(&st.colors, si);
                    let pts: Vec<(f64, f64)> = s.points.iter().map(|q| layout.point_px(q)).collect();
                    if data.kind == ChartKind::Area && pts.len() >= 2 {
                        let mut b = PathBuilder::fill();
                        b.move_to(at(pts[0].0, layout.baseline));
                        for q in &pts {
                            b.line_to(at(q.0, q.1));
                        }
                        b.line_to(at(pts[pts.len() - 1].0, layout.baseline));
                        b.close();
                        if let Ok(path) = b.build() {
                            window.paint_path(path, color.opacity(0.22));
                        }
                    }
                    stroke(window, &pts, 2.0, color);
                    if pts.len() <= 80 {
                        for q in &pts {
                            let d = 3.0;
                            window.paint_quad(quad(
                                rect(Rect { x: q.0 - d, y: q.1 - d, w: d * 2.0, h: d * 2.0 }),
                                px(3.),
                                color,
                                px(1.5),
                                st.panel,
                                BorderStyle::Solid,
                            ));
                        }
                    }
                }
            }
            ChartKind::Scatter => {
                for (si, s) in data.series.iter().enumerate() {
                    let color = series_color(&st.colors, si);
                    for q in &s.points {
                        let (x, y) = layout.point_px(q);
                        let d = 3.5;
                        window.paint_quad(quad(
                            rect(Rect { x: x - d, y: y - d, w: d * 2.0, h: d * 2.0 }),
                            px(4.),
                            color.opacity(0.7),
                            px(1.0),
                            color,
                            BorderStyle::Solid,
                        ));
                    }
                }
            }
            ChartKind::Histogram => {
                if let Some(Distribution::Histogram(edges)) = &data.distribution {
                    let color = series_color(&st.colors, 0);
                    for (i, pt) in data.series[0].points.iter().enumerate().filter(|(_, pt)| pt.y > 0.0) {
                        if let Some(mut r) = layout.histogram_rect(edges, i, pt) {
                            if r.w > 3.0 {
                                r.x += 0.5;
                                r.w -= 1.0;
                            }
                            let hot = hover.is_some_and(|t| t.point == i);
                            window.paint_quad(fill(rect(r), color.opacity(if hot { 1.0 } else { 0.78 })));
                        }
                    }
                }
            }
            ChartKind::BoxPlot => {
                if let (Some(Distribution::Boxes(boxes)), XScale::Band(band)) =
                    (&data.distribution, &layout.x)
                {
                    let color = series_color(&st.colors, 0);
                    let half = (band.width() * 0.28).min(28.0);
                    for (i, b) in boxes.iter().enumerate() {
                        let x = band.centre(i);
                        let y = |v| layout.y.map(v);
                        let (top, bottom) = (y(b.q3), y(b.q1));
                        let hot = hover.is_some_and(|t| t.point == i);
                        let outline = color.opacity(if hot { 1.0 } else { 0.85 });
                        let (lo, hi) = (y(b.lower), y(b.upper));
                        stroke(window, &[(x, lo), (x, hi)], 1.2, outline);
                        for yy in [lo, hi] {
                            stroke(window, &[(x - half * 0.55, yy), (x + half * 0.55, yy)], 1.2, outline);
                        }
                        let box_rect =
                            Rect { x: x - half, y: top, w: half * 2.0, h: (bottom - top).max(1.5) };
                        // Paint an opaque base to hide the whisker segment behind the box.
                        window.paint_quad(fill(rect(box_rect), st.panel));
                        window.paint_quad(quad(
                            rect(box_rect),
                            px(2.),
                            color.opacity(if hot { 0.42 } else { 0.28 }),
                            px(1.0),
                            outline,
                            BorderStyle::Solid,
                        ));
                        let yy = y(b.median);
                        stroke(window, &[(x - half, yy), (x + half, yy)], 2.0, color);
                    }
                }
            }
            ChartKind::Pie => {}
        }
        // Guide and markers for the hovered position.
        if let (false, Some(r), Some(t)) = (data.kind.is_distribution(), &readout, hover) {
            if matches!(data.kind, ChartKind::Line | ChartKind::Area) {
                stroke(window, &[(r.anchor.0, p.y), (r.anchor.0, p.y + p.h)], 1.0, st.muted.opacity(0.6));
            }
            for (si, _, _) in &r.rows {
                let s = &data.series[*si];
                let pt = if *si == t.series {
                    s.points[t.point]
                } else {
                    // The point this row's value belongs to: same x for categories, nearest otherwise.
                    let x = data.series[t.series].points[t.point].x;
                    *s.points
                        .iter()
                        .min_by(|a, b| (a.x - x).abs().total_cmp(&(b.x - x).abs()))
                        .unwrap_or(&s.points[0])
                };
                if data.kind != ChartKind::Bar {
                    let (x, y) = layout.point_px(&pt);
                    window.paint_quad(quad(
                        rect(Rect { x: x - 5.0, y: y - 5.0, w: 10.0, h: 10.0 }),
                        px(5.),
                        series_color(&st.colors, *si),
                        px(2.0),
                        st.fg,
                        BorderStyle::Solid,
                    ));
                }
            }
        }
    }

    if let Some(r) = readout {
        paint_readout(window, cx, bounds, &r, st, &text, &measure);
    }
}

type TextFn<'a> = &'a dyn Fn(&mut Window, &mut gpui_kit::App, &str, f64, f64, Hsla) -> f64;
type MeasureFn<'a> = &'a dyn Fn(&mut Window, &str) -> f64;

#[allow(clippy::too_many_arguments)]
fn paint_pie(
    window: &mut Window,
    cx: &mut gpui_kit::App,
    bounds: Bounds<Pixels>,
    layout: &Layout,
    hover: Option<Target>,
    st: &Style,
    text: TextFn,
    measure: MeasureFn,
) {
    let Some((cx0, cy0, r)) = layout.pie else { return };
    let at = |x: f64, y: f64| bounds.origin + point(px(x as f32), px(y as f32));
    for sl in &layout.slices {
        let color = series_color(&st.colors, sl.point);
        let hot = hover.is_some_and(|t| t.point == sl.point);
        let grow = if hot { 4.0 } else { 0.0 };
        let mut b = PathBuilder::fill();
        b.move_to(at(cx0, cy0));
        let steps = (((sl.end - sl.start) / 0.04).ceil() as usize).max(2);
        for i in 0..=steps {
            let a = sl.start + (sl.end - sl.start) * i as f64 / steps as f64 - FRAC_PI_2;
            b.line_to(at(cx0 + (r + grow) * a.cos(), cy0 + (r + grow) * a.sin()));
        }
        b.close();
        if let Ok(path) = b.build() {
            window.paint_path(path, color.opacity(if hot { 1.0 } else { 0.9 }));
        }
        // A thin gap between slices, in the panel colour.
        let mut e = PathBuilder::stroke(px(1.5));
        e.move_to(at(cx0, cy0));
        let a = sl.start - FRAC_PI_2;
        e.line_to(at(cx0 + (r + grow) * a.cos(), cy0 + (r + grow) * a.sin()));
        if let Ok(path) = e.build() {
            window.paint_path(path, st.panel);
        }
        if sl.fraction >= 0.07 {
            let label = format!("{:.0}%", sl.fraction * 100.0);
            let mid = (sl.start + sl.end) / 2.0 - FRAC_PI_2;
            let w = measure(window, &label);
            text(
                window,
                cx,
                &label,
                cx0 + r * 0.62 * mid.cos() - w / 2.0,
                cy0 + r * 0.62 * mid.sin() - 7.0,
                st.panel,
            );
        }
    }
}

fn fit_label(window: &mut Window, label: &str, max_width: f64, measure: MeasureFn) -> String {
    // Bound shaping work even for text values from untrusted query results.
    let mut out: String = label.chars().take(96).collect();
    if out.len() == label.len() && measure(window, &out) <= max_width {
        return out;
    }
    let cuts: Vec<_> = out.char_indices().map(|(i, _)| i).chain(std::iter::once(out.len())).collect();
    let (mut lo, mut hi) = (0, cuts.len());
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        let candidate = format!("{}…", &out[..cuts[mid]]);
        if measure(window, &candidate) <= max_width {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    out.truncate(cuts[lo]);
    out.push('…');
    out
}

fn paint_readout(
    window: &mut Window,
    cx: &mut gpui_kit::App,
    bounds: Bounds<Pixels>,
    r: &Readout,
    st: &Style,
    text: TextFn,
    measure: MeasureFn,
) {
    let pad = 8.0;
    let (bw, bh) = (f64::from(f32::from(bounds.size.width)), f64::from(f32::from(bounds.size.height)));
    let title = fit_label(window, &r.title, (bw - 2.0 * pad - 8.0).max(1.0), measure);
    let rows: Vec<String> = r
        .rows
        .iter()
        .map(|(_, n, v)| fit_label(window, &format!("{n}: {v}"), (bw - 2.0 * pad - 22.0).max(1.0), measure))
        .collect();
    let width = std::iter::once(measure(window, &title))
        .chain(rows.iter().map(|s| measure(window, s) + 14.0))
        .fold(0.0f64, f64::max)
        + pad * 2.0;
    let height = (rows.len() + 1) as f64 * f64::from(LINE_H) + pad * 2.0 - 2.0;
    if width + 8.0 > bw || height + 8.0 > bh {
        return;
    }
    // Beside the point, flipped to its other side when it would leave the plot.
    let mut x = r.anchor.0 + 14.0;
    if x + width > bw - 4.0 {
        x = r.anchor.0 - 14.0 - width;
    }
    let x = x.clamp(4.0, bw - width - 4.0);
    let y = (r.anchor.1 - height / 2.0).clamp(4.0, (bh - height - 4.0).max(4.0));
    let at = |x: f64, y: f64| bounds.origin + point(px(x as f32), px(y as f32));
    window.paint_quad(quad(
        Bounds { origin: at(x, y), size: size(px(width as f32), px(height as f32)) },
        px(5.),
        st.panel,
        px(1.),
        st.border,
        BorderStyle::Solid,
    ));
    text(window, cx, &title, x + pad, y + pad - 1.0, st.muted);
    for (i, ((si, _, _), line)) in r.rows.iter().zip(&rows).enumerate() {
        let ty = y + pad - 1.0 + (i + 1) as f64 * f64::from(LINE_H);
        window.paint_quad(fill(
            Bounds { origin: at(x + pad, ty + 4.0), size: size(px(8.), px(8.)) },
            series_color(&st.colors, *si),
        ));
        text(window, cx, line, x + pad + 14.0, ty, st.fg);
    }
}

// Export the displayed summary, not raw query data. JSON preserves numeric types and avoids
// treating untrusted categorical text as spreadsheet formulas.
fn distribution_summary(data: &ChartData) -> Option<String> {
    use serde_json::json;
    let rows: Vec<_> = match data.distribution.as_ref()? {
        Distribution::Histogram(edges) => data.series[0]
            .points
            .iter()
            .enumerate()
            .map(|(i, p)| {
                json!({
                    "lower": edges[i], "upper": edges[i + 1],
                    "upper_inclusive": i + 2 == edges.len(), "count": p.y as usize
                })
            })
            .collect(),
        Distribution::Boxes(boxes) => boxes
            .iter()
            .zip(&data.categories)
            .map(|(b, name)| {
                json!({
                    "group": name, "count": b.count, "q1": b.q1, "median": b.median, "q3": b.q3,
                    "lower_whisker": b.lower, "upper_whisker": b.upper, "outliers": b.outliers
                })
            })
            .collect(),
    };
    let value_column = if data.kind == ChartKind::Histogram { &data.x_title } else { &data.y_title };
    serde_json::to_string_pretty(&json!({
        "chart": data.kind.label(), "value_column": value_column, "notes": data.notes, "rows": rows
    }))
    .ok()
}

/// The chart asks its host for things only the host can do.
pub enum ChartEvent {
    /// Escape with nothing left to hide: back to the editor.
    Leave,
}

impl EventEmitter<ChartEvent> for ChartPanel {}

impl Render for ChartPanel {
    /// The panel itself holds the keyboard focus, whatever it shows. Tracking it only on the plot left the
    /// focus on an element that is not drawn when the result has no rows or nothing to plot, so the keys
    /// (including `ctrl-1` and `escape`) went nowhere and only a click got out.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content(window, cx);
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .child(content)
    }
}

impl ChartPanel {
    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = cx.theme().clone();
        let Some(rs) = self.result.clone() else {
            return EmptyState::new(gpui_kit::assets::IconName::ChartColumn, "Nothing to chart")
                .description("Run a query; its result is charted here.")
                .into_any_element();
        };
        let Some(spec) = self.spec.clone() else {
            return EmptyState::new(gpui_kit::assets::IconName::ChartColumn, "Nothing to chart")
                .description("This result has no text, date or number column to plot.")
                .into_any_element();
        };
        let colors = palette(cx);
        let kinds = h_flex().gap_0p5().flex_wrap().children(
            ChartKind::ALL
                .into_iter()
                .enumerate()
                .filter(|(_, k)| !k.is_distribution() || self.metric.is_some())
                .map(|(i, k)| {
                    Button::new(("chart-kind", i))
                        .small()
                        .ghost()
                        .label(k.label())
                        .selected(spec.kind == k)
                        .on_click(cx.listener(move |this, _, _, cx| this.set_kind(k, cx)))
                }),
        );
        let y_chips = h_flex().gap_0p5().flex_wrap().children(
            rs.columns
                .iter()
                .enumerate()
                .filter(|(_, c)| is_numeric(c) || spec.aggregate == Aggregate::Count)
                .map(|(i, c)| {
                    let on = spec.ys.contains(&i);
                    Button::new(("chart-y", i))
                        .small()
                        .ghost()
                        .label(c.name.clone())
                        .selected(on)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_y(i, cx)))
                }),
        );
        let caption =
            |t: &'static str| div().text_size(gpui_kit::px(11.)).text_color(theme.muted_foreground).child(t);
        let select_label = |label, widget: gpui_kit::AnyElement| {
            h_flex().gap_1().items_center().child(caption(label)).child(widget)
        };
        let settings = h_flex().gap_3().flex_wrap().items_center();
        let settings = match spec.kind {
            ChartKind::Histogram | ChartKind::BoxPlot => {
                let settings = settings.child(select_label(
                    "Value",
                    div().w(px(180.)).child(Select::new(&self.metric_select).small()).into_any_element(),
                ));
                if spec.kind == ChartKind::Histogram {
                    settings.child(select_label(
                        "Bins",
                        div().w(px(90.)).child(Select::new(&self.bins_select).small()).into_any_element(),
                    ))
                } else {
                    settings.child(select_label(
                        "Group",
                        div().w(px(150.)).child(Select::new(&self.group_select).small()).into_any_element(),
                    ))
                }
            }
            _ => settings
                .child(select_label(
                    "X",
                    div().w(px(150.)).child(Select::new(&self.x_select).small()).into_any_element(),
                ))
                .child(h_flex().gap_1().items_center().child(caption("Y")).child(y_chips))
                .child(select_label(
                    "Series",
                    div().w(px(130.)).child(Select::new(&self.series_select).small()).into_any_element(),
                ))
                .child(select_label(
                    "Aggregate",
                    div().w(px(100.)).child(Select::new(&self.agg_select).small()).into_any_element(),
                )),
        };
        let settings = if spec.kind.is_distribution() && self.data.is_ok() {
            settings.child(
                Button::new("copy-distribution")
                    .small()
                    .ghost()
                    .label(if self.summary_copied { "Copied JSON" } else { "Copy summary JSON" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Ok(data) = &this.data
                            && let Some(summary) = distribution_summary(data)
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(summary));
                            this.summary_copied = true;
                            cx.notify();
                        }
                    })),
            )
        } else {
            settings
        };
        let controls = v_flex()
            .px_2()
            .py_1()
            .gap_1()
            .text_size(CHROME_TEXT_SIZE)
            .border_b_1()
            .border_color(theme.border)
            .child(kinds)
            .child(settings);

        let body = match &self.data {
            Err(msg) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .text_color(theme.muted_foreground)
                .child(msg.clone())
                .into_any_element(),
            Ok(data) => {
                let legend_items: Vec<(Hsla, String)> = if data.kind.is_distribution() {
                    Vec::new()
                } else if data.kind == ChartKind::Pie {
                    data.categories
                        .iter()
                        .enumerate()
                        .map(|(i, c)| (series_color(&colors, i), c.clone()))
                        .collect()
                } else {
                    data.series
                        .iter()
                        .enumerate()
                        .map(|(i, s)| (series_color(&colors, i), s.name.clone()))
                        .collect()
                };
                let legend = h_flex().px_3().gap_3().flex_wrap().text_size(CHROME_TEXT_SIZE).children(
                    legend_items.into_iter().map(|(c, n)| {
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().size(px(9.)).rounded_sm().bg(c))
                            .child(div().text_color(theme.muted_foreground).child(n))
                    }),
                );
                let style = Style {
                    fg: theme.foreground,
                    muted: theme.muted_foreground,
                    grid: theme.border.opacity(0.55),
                    axis: theme.muted_foreground.opacity(0.6),
                    panel: theme.popover,
                    border: theme.border,
                    colors,
                    font: {
                        let mut ts = window.text_style();
                        ts.font_family = theme.font_family.clone();
                        ts.font()
                    },
                };
                let (data_for_paint, hover) = (data.clone(), self.hover);
                let bounds_cell = self.plot_bounds.clone();
                let layout_cell = self.painted_layout.clone();
                let mut notes = data.notes.iter();
                let statistic = data.kind.is_distribution().then(|| notes.next()).flatten().cloned();
                let warnings: Vec<_> = notes.cloned().collect();
                let titles = format!("{}  ·  {}", data.y_title, data.x_title);
                let plot = canvas(
                    {
                        let bounds_cell = bounds_cell.clone();
                        move |bounds, _, _| {
                            bounds_cell.set(bounds);
                            bounds
                        }
                    },
                    move |_, bounds: Bounds<Pixels>, window, cx| {
                        let (w, h) = (
                            f64::from(f32::from(bounds.size.width)),
                            f64::from(f32::from(bounds.size.height)),
                        );
                        let mut cache = layout_cell.borrow_mut();
                        if w >= 120.0 && h >= 64.0 {
                            if cache.as_ref().is_none_or(|(cw, ch, _)| *cw != w || *ch != h) {
                                *cache = Some((w, h, Layout::new(&data_for_paint, w, h)));
                            }
                            let (_, _, layout) = cache.as_ref().expect("a valid plot has a layout");
                            paint_chart(window, cx, bounds, &data_for_paint, layout, hover, &style);
                        } else {
                            cache.take();
                            let hint = "Expand results to fit the chart";
                            let line = shape(window, hint, px(11.0), style.muted, &style.font);
                            if line.width + px(16.0) <= bounds.size.width && h >= 18.0 {
                                let _ = line.paint(
                                    bounds.origin + point(px(8.0), px((h as f32 - LINE_H) * 0.5)),
                                    px(LINE_H),
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        }
                    },
                )
                .size_full();
                v_flex()
                    .size_full()
                    .child(legend)
                    .child(
                        div()
                            .id("chart-plot")
                            .flex_1()
                            .min_h_0()
                            .mx_2()
                            .relative()
                            .on_mouse_move(
                                cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.on_move(ev, cx)),
                            )
                            .on_mouse_down(
                                gpui_kit::MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    window.focus(&this.focus, cx);
                                }),
                            )
                            .child(plot),
                    )
                    .child(
                        h_flex()
                            .px_3()
                            .pb_1()
                            .gap_3()
                            .flex_wrap()
                            .text_size(gpui_kit::px(11.))
                            .text_color(theme.muted_foreground)
                            .child(div().child(titles))
                            .children(statistic.into_iter().map(|n| div().child(n)))
                            .children(warnings.into_iter().map(|n| div().text_color(theme.warning).child(n))),
                    )
                    .into_any_element()
            }
        };
        v_flex().size_full().child(controls).child(body).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use theta_core::{Column, TypeKind, Value};

    fn result() -> Arc<ResultSet> {
        let col = |n: &str, kind| Column { name: n.into(), type_name: String::new(), kind, origin: None };
        Arc::new(ResultSet {
            columns: vec![
                col("country", TypeKind::Text),
                col("n", TypeKind::Integer),
                col("m", TypeKind::Integer),
            ],
            rows: vec![
                vec![Value::Text("SE".into()), Value::Int(3), Value::Int(4)],
                vec![Value::Text("NO".into()), Value::Int(5), Value::Int(6)],
                vec![Value::Text("SE".into()), Value::Int(7), Value::Int(8)],
            ],
            truncated: false,
        })
    }

    #[gpui_kit::test]
    fn a_two_column_result_charts_at_once_and_the_controls_change_it(cx: &mut TestAppContext) {
        cx.update(theta_ui::init);
        let (panel, vcx) = cx.add_window_view(ChartPanel::new);
        panel.update_in(vcx, |p, window, cx| {
            p.set_result(result(), window, cx);
            let d = p.data.as_ref().expect("a chart without touching a control");
            assert_eq!(
                (d.kind, d.categories.clone()),
                (ChartKind::Bar, vec!["SE".to_string(), "NO".to_string()])
            );
            assert_eq!(d.series.len(), 2, "both numeric columns are charted");
            assert_eq!(d.series[0].points[0].y, 10.0, "SE: 3 + 7");

            p.toggle_y(2, cx);
            assert_eq!(p.data.as_ref().unwrap().series.len(), 1);
            p.toggle_y(1, cx);
            assert_eq!(p.data.as_ref().unwrap().series.len(), 1, "the last Y column cannot be switched off");

            p.set_kind(ChartKind::Pie, cx);
            assert_eq!(p.data.as_ref().unwrap().kind, ChartKind::Pie);
            p.cycle_aggregate(window, cx);
            assert_eq!(p.spec.as_ref().unwrap().aggregate, Aggregate::Avg);
            assert_eq!(p.data.as_ref().unwrap().series[0].points[0].y, 5.0, "SE: (3 + 7) / 2 as m");

            // The same result again keeps the choices; a new one starts from the suggestion.
            p.set_result(result(), window, cx);
            assert_eq!(p.spec.as_ref().unwrap().kind, ChartKind::Bar, "a new result resets the spec");
            p.clear(cx);
            assert!(p.data.is_err() && p.spec.is_none());
        });
    }

    #[gpui_kit::test]
    fn the_same_result_keeps_the_users_choices(cx: &mut TestAppContext) {
        cx.update(theta_ui::init);
        let (panel, vcx) = cx.add_window_view(ChartPanel::new);
        let rs = result();
        panel.update_in(vcx, |p, window, cx| {
            p.set_result(rs.clone(), window, cx);
            p.set_kind(ChartKind::Line, cx);
            p.set_result(rs.clone(), window, cx);
            assert_eq!(p.spec.as_ref().unwrap().kind, ChartKind::Line);
        });
    }

    #[gpui_kit::test]
    fn distribution_controls_leave_the_cartesian_configuration_intact(cx: &mut TestAppContext) {
        cx.update(theta_ui::init);
        let (panel, vcx) = cx.add_window_view(ChartPanel::new);
        panel.update_in(vcx, |p, window, cx| {
            p.set_result(result(), window, cx);
            p.set_kind(ChartKind::Histogram, cx);
            assert!(matches!(p.data.as_ref().unwrap().distribution, Some(Distribution::Histogram(_))));
            p.metric = Some(2);
            p.bins = Bins::Ten;
            p.rebuild(cx);
            let plot = p.data.as_ref().unwrap();
            assert_eq!(plot.x_title, "m");
            assert_eq!(plot.series[0].points.len(), 10);
            let summary: serde_json::Value =
                serde_json::from_str(&distribution_summary(plot).unwrap()).unwrap();
            assert_eq!(summary["value_column"], "m");
            assert_eq!(summary["rows"][9]["upper_inclusive"], true);
            assert_eq!(summary["rows"][9]["count"], 1);
            p.box_group = Some(0);
            p.set_kind(ChartKind::BoxPlot, cx);
            let boxes = p.data.as_ref().unwrap();
            assert!(matches!(boxes.distribution, Some(Distribution::Boxes(_))));
            assert_eq!(boxes.categories, ["SE", "NO"]);
            assert_eq!(p.spec.as_ref().unwrap().series, None);
            p.set_kind(ChartKind::Bar, cx);
            assert_eq!(p.data.as_ref().unwrap().x_title, "country");
            assert_eq!(p.data.as_ref().unwrap().series.len(), 2);
        });
    }

    #[gpui_kit::test]
    fn a_result_with_nothing_plottable_says_so(cx: &mut TestAppContext) {
        cx.update(theta_ui::init);
        let (panel, vcx) = cx.add_window_view(ChartPanel::new);
        let rs = Arc::new(ResultSet {
            columns: vec![Column {
                name: "j".into(),
                type_name: "jsonb".into(),
                kind: TypeKind::Json,
                origin: None,
            }],
            rows: vec![vec![Value::Json("{}".into())]],
            truncated: false,
        });
        panel.update_in(vcx, |p, window, cx| {
            p.set_result(rs, window, cx);
            assert!(p.spec.is_none());
            assert!(p.data.as_ref().unwrap_err().contains("no text, date or number"));
        });
    }
}
