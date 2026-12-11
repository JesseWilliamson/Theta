//! The rows of the Layers panel as plain data: which controls a layer's style has, grouped
//! into sections, and what each does to a `LayerStyle`. The panel renders them and the
//! keyboard handler operates the same rows, so a mouse and a keyboard can never disagree.

use crate::classify::Method;
use crate::ramp::PaletteId;
use crate::style::{
    BinValue, ColorBy, ColorScheme, ColorSpec, LayerKind, LayerStyle, RadiusBy, Simplify, TilingMode,
    WidthBy,
};
use std::rc::Rc;

/// A group of rows under one heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sect {
    Type,
    Colour,
    Size,
    Aggregation,
    Tiling,
    Labels,
    /// The footer (Reset to defaults).
    Footer,
}

impl Sect {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Sect::Type => "Type",
            Sect::Colour => "Colour",
            Sect::Size => "Size",
            Sect::Aggregation => "Aggregation",
            Sect::Tiling => "Simplification and tiling",
            Sect::Labels => "Labels",
            Sect::Footer => "",
        }
    }
}

pub(crate) type Edit = Rc<dyn Fn(&mut LayerStyle)>;
pub(crate) type EditAt = Rc<dyn Fn(&mut LayerStyle, usize)>;

/// What a row's control does.
#[derive(Clone)]
pub(crate) enum Ctl {
    /// A value with minus and plus.
    Step { text: String, dec: Edit, inc: Edit },
    /// One of several values; `checked` is the current index.
    Choice { value: String, items: Vec<String>, checked: Option<usize>, apply: EditAt },
    /// On or off.
    Toggle { on: bool, flip: Edit },
    /// An explanation; not focusable.
    Note(String),
    /// Reset to defaults.
    Reset,
}

#[derive(Clone)]
pub(crate) struct Row {
    pub sect: Sect,
    pub label: String,
    pub ctl: Ctl,
}

impl Row {
    pub(crate) fn focusable(&self) -> bool {
        !matches!(self.ctl, Ctl::Note(_))
    }
}

/// What the rows need to know about the layer besides its style.
#[derive(Clone, Debug, Default)]
pub(crate) struct PanelInfo {
    /// Every value column.
    pub all_cols: Vec<String>,
    /// The numeric ones.
    pub numeric: Vec<String>,
    /// Names of the other geometry layers (arc destinations).
    pub other_layers: Vec<String>,
    /// The layer has only point geometry.
    pub only_points: bool,
    /// The layer is drawn from tiles now.
    pub tiled: bool,
}

fn step(sect: Sect, label: &str, text: String, dec: impl Fn(&mut LayerStyle) + 'static, inc: impl Fn(&mut LayerStyle) + 'static) -> Row {
    Row { sect, label: label.into(), ctl: Ctl::Step { text, dec: Rc::new(dec), inc: Rc::new(inc) } }
}

fn choice(
    sect: Sect,
    label: &str,
    value: String,
    items: Vec<String>,
    checked: Option<usize>,
    apply: impl Fn(&mut LayerStyle, usize) + 'static,
) -> Row {
    Row { sect, label: label.into(), ctl: Ctl::Choice { value, items, checked, apply: Rc::new(apply) } }
}

fn toggle(sect: Sect, label: &str, on: bool, flip: impl Fn(&mut LayerStyle) + 'static) -> Row {
    Row { sect, label: label.into(), ctl: Ctl::Toggle { on, flip: Rc::new(flip) } }
}

fn note(sect: Sect, text: impl Into<String>) -> Row {
    Row { sect, label: String::new(), ctl: Ctl::Note(text.into()) }
}

/// A "None" entry followed by `cols`; the index of `current` in it.
fn optional(none: &str, cols: &[String], current: Option<&String>) -> (Vec<String>, Option<usize>) {
    let mut items = vec![none.to_string()];
    items.extend(cols.iter().cloned());
    let checked = current.and_then(|c| items.iter().position(|i| i == c)).or(Some(0));
    (items, checked)
}

fn palette_items() -> Vec<String> {
    PaletteId::ALL.iter().map(|p| p.label().to_string()).collect()
}

fn method_items() -> Vec<String> {
    Method::ALL.iter().map(|m| m.label().to_string()).collect()
}

fn by_column(s: &mut LayerStyle) -> Option<&mut ColorBy> {
    match &mut s.color {
        ColorSpec::ByColumn(c) => Some(c),
        ColorSpec::Single(_) => None,
    }
}

fn colour_by_rows(out: &mut Vec<Row>, style: &LayerStyle, info: &PanelInfo) {
    let cur = match &style.color {
        ColorSpec::ByColumn(c) => Some(&c.column),
        ColorSpec::Single(_) => None,
    };
    let (items, checked) = optional("Single colour", &info.all_cols, cur);
    let (names, numeric) = (info.all_cols.clone(), info.numeric.clone());
    out.push(choice(
        Sect::Colour,
        "Colour by",
        cur.cloned().unwrap_or_else(|| "Single colour".into()),
        items,
        checked,
        move |s, i| {
            if i == 0 {
                s.color = ColorSpec::Single(None);
                return;
            }
            let column = names[i - 1].clone();
            s.color = ColorSpec::ByColumn(if numeric.contains(&column) {
                ColorBy {
                    column,
                    scheme: ColorScheme::Numeric { method: Method::Quantile, classes: 7 },
                    palette: PaletteId::Viridis,
                    reversed: false,
                }
            } else {
                ColorBy { column, scheme: ColorScheme::Categorical { top_n: 8 }, palette: PaletteId::Tableau10, reversed: false }
            });
        },
    ));
    let ColorSpec::ByColumn(by) = &style.color else { return };
    match by.scheme {
        ColorScheme::Numeric { method, classes } => {
            let mi = Method::ALL.iter().position(|m| *m == method);
            out.push(choice(Sect::Colour, "Classes", method.label().into(), method_items(), mi, |s, i| {
                if let Some(c) = by_column(s)
                    && let ColorScheme::Numeric { method, .. } = &mut c.scheme
                {
                    *method = Method::ALL[i];
                }
            }));
            let bump = |d: i32| {
                move |s: &mut LayerStyle| {
                    if let Some(c) = by_column(s)
                        && let ColorScheme::Numeric { classes, .. } = &mut c.scheme
                    {
                        *classes = (*classes as i32 + d).clamp(5, 9) as usize;
                    }
                }
            };
            out.push(step(Sect::Colour, "Class count", classes.to_string(), bump(-1), bump(1)));
        }
        ColorScheme::Categorical { top_n } => {
            let bump = |d: i32| {
                move |s: &mut LayerStyle| {
                    if let Some(c) = by_column(s)
                        && let ColorScheme::Categorical { top_n } = &mut c.scheme
                    {
                        *top_n = (*top_n as i32 + d).clamp(2, 10) as usize;
                    }
                }
            };
            out.push(step(Sect::Colour, "Top values", top_n.to_string(), bump(-1), bump(1)));
        }
    }
    let pi = PaletteId::ALL.iter().position(|p| *p == by.palette);
    out.push(choice(Sect::Colour, "Palette", by.palette.label().into(), palette_items(), pi, |s, i| {
        if let Some(c) = by_column(s) {
            c.palette = PaletteId::ALL[i];
        }
    }));
    out.push(toggle(Sect::Colour, "Reverse palette", by.reversed, |s| {
        if let Some(c) = by_column(s) {
            c.reversed = !c.reversed;
        }
    }));
}

fn opacity_row(out: &mut Vec<Row>, style: &LayerStyle, sect: Sect) {
    let pct = |s: &mut LayerStyle, d: f32| s.opacity = ((s.opacity * 100.0 + d).round() / 100.0).clamp(0.1, 1.0);
    out.push(step(sect, "Opacity", format!("{:.0}%", style.opacity * 100.0), move |s| pct(s, -10.0), move |s| pct(s, 10.0)));
}

fn width_by_rows(out: &mut Vec<Row>, current: Option<&WidthBy>, numeric: &[String], arcs: bool) {
    let (items, checked) = optional("None", numeric, current.map(|w| &w.column));
    let names = numeric.to_vec();
    out.push(choice(
        Sect::Size,
        "Width by",
        current.map_or_else(|| "None".into(), |w| w.column.clone()),
        items,
        checked,
        move |s, i| {
            let by = (i > 0).then(|| WidthBy { column: names[i - 1].clone(), min_px: 1.0, max_px: 8.0 });
            if arcs {
                s.arcs.width_by = by;
            } else {
                s.lines.width_by = by;
            }
        },
    ));
}

fn palette_rows(out: &mut Vec<Row>, sect: Sect, palette: PaletteId, reversed: bool, heat: bool) {
    let pi = PaletteId::ALL.iter().position(|p| *p == palette);
    out.push(choice(sect, "Palette", palette.label().into(), palette_items(), pi, move |s, i| {
        let p = PaletteId::ALL[i];
        if heat {
            s.heatmap.palette = p;
        } else {
            s.bins.palette = p;
        }
    }));
    out.push(toggle(sect, "Reverse palette", reversed, move |s| {
        if heat {
            s.heatmap.reversed = !s.heatmap.reversed;
        } else {
            s.bins.reversed = !s.bins.reversed;
        }
    }));
}

fn tiling_rows(out: &mut Vec<Row>, style: &LayerStyle, info: &PanelInfo) {
    let tl = &style.tiling;
    let s = Sect::Tiling;
    if !style.kind.can_tile() {
        // Arcs and labels have no tiles, but the same budget applies to how many are drawn.
        let what = if style.kind == LayerKind::Arcs { "arcs" } else { "labels" };
        let n = crate::arc::budget(tl.point_budget, tl.keep_every_feature);
        out.push(note(
            s,
            if n == usize::MAX {
                format!("Every {what} in view is drawn.")
            } else {
                format!("At most {} {what} are drawn at once; more are thinned evenly.", thousands(n))
            },
        ));
        if !tl.keep_every_feature {
            out.push(step(
                s,
                "Point budget",
                tl.point_budget.to_string(),
                |s| s.tiling.point_budget = (s.tiling.point_budget / 2).max(500),
                |s| s.tiling.point_budget = (s.tiling.point_budget * 2).min(500_000),
            ));
        }
        out.push(toggle(s, "Keep every feature", tl.keep_every_feature, |s| {
            s.tiling.keep_every_feature = !s.tiling.keep_every_feature
        }));
        return;
    }
    let modes = ["Auto", "On", "Off"].map(String::from).to_vec();
    let mi = [TilingMode::Auto, TilingMode::On, TilingMode::Off].iter().position(|m| *m == tl.mode);
    let label = match tl.mode {
        TilingMode::Auto => format!("Auto ({})", if info.tiled { "on" } else { "off" }),
        TilingMode::On => "On".into(),
        TilingMode::Off => "Off".into(),
    };
    out.push(choice(s, "Tiles", label, modes, mi, |s, i| {
        s.tiling.mode = [TilingMode::Auto, TilingMode::On, TilingMode::Off][i]
    }));
    if !info.tiled {
        out.push(note(s, "Drawn from the full data; tiles start above 20,000 features."));
        return;
    }
    out.push(step(
        s,
        "Detail",
        format!("{:.1} px", tl.detail_px),
        |s| s.tiling.detail_px = (s.tiling.detail_px - 0.2).max(0.0),
        |s| s.tiling.detail_px = (s.tiling.detail_px + 0.2).min(8.0),
    ));
    let algos: Vec<String> = Simplify::ALL.iter().map(|a| a.label().to_string()).collect();
    let ai = Simplify::ALL.iter().position(|a| *a == tl.simplify);
    out.push(choice(s, "Simplify", tl.simplify.label().into(), algos, ai, |s, i| s.tiling.simplify = Simplify::ALL[i]));
    if info.only_points {
        out.push(step(
            s,
            "Point budget",
            tl.point_budget.to_string(),
            |s| s.tiling.point_budget = (s.tiling.point_budget / 2).max(500),
            |s| s.tiling.point_budget = (s.tiling.point_budget * 2).min(500_000),
        ));
    }
    out.push(toggle(s, "Drop tiny polygons", tl.drop_tiny_polygons, |s| s.tiling.drop_tiny_polygons = !s.tiling.drop_tiny_polygons));
    out.push(toggle(s, "Keep every feature", tl.keep_every_feature, |s| s.tiling.keep_every_feature = !s.tiling.keep_every_feature));
    out.push(toggle(s, "Show tile boundaries", tl.show_boundaries, |s| s.tiling.show_boundaries = !s.tiling.show_boundaries));
}

/// The rows for a layer with `style`, in display order. The last row is always Reset.
pub(crate) fn style_rows(style: &LayerStyle, info: &PanelInfo) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let kinds: Vec<String> = LayerKind::ALL.iter().map(|k| k.label().to_string()).collect();
    let ki = LayerKind::ALL.iter().position(|k| *k == style.kind);
    let (only_points, others) = (info.only_points, info.other_layers.clone());
    let first_text = info.all_cols.iter().find(|c| !info.numeric.contains(c)).cloned();
    out.push(choice(Sect::Type, "Type", style.kind.label().into(), kinds, ki, move |s, i| {
        let k = LayerKind::ALL[i];
        s.kind = k;
        // Choosing Arcs for points needs a second layer for the other end; pick the first one.
        if k == LayerKind::Arcs && only_points && s.arcs.dest.is_none() {
            s.arcs.dest = others.first().cloned();
        }
        if k == LayerKind::Labels && s.labels.column.is_none() {
            s.labels.column = first_text.clone();
        }
    }));
    out.push(note(Sect::Type, style.kind.hint()));

    match style.kind {
        LayerKind::Auto | LayerKind::Points => {
            colour_by_rows(&mut out, style, info);
            opacity_row(&mut out, style, Sect::Colour);
            if style.kind == LayerKind::Points || !info.only_points {
                out.push(step(
                    Sect::Size,
                    "Outline",
                    format!("{:.1} px", style.stroke_width),
                    |s| s.stroke_width = (s.stroke_width - 0.5).max(0.0),
                    |s| s.stroke_width = (s.stroke_width + 0.5).min(8.0),
                ));
            }
            if info.only_points || style.kind == LayerKind::Points {
                out.push(step(
                    Sect::Size,
                    "Radius",
                    format!("{:.1} px", style.points.radius_px),
                    |s| s.points.radius_px = (s.points.radius_px - 0.5).max(0.5),
                    |s| s.points.radius_px = (s.points.radius_px + 0.5).min(40.0),
                ));
                let cur = style.points.radius_by.as_ref().map(|r| &r.column);
                let (items, checked) = optional("None", &info.numeric, cur);
                let names = info.numeric.clone();
                out.push(choice(
                    Sect::Size,
                    "Size by",
                    cur.cloned().unwrap_or_else(|| "None".into()),
                    items,
                    checked,
                    move |s, i| {
                        s.points.radius_by =
                            (i > 0).then(|| RadiusBy { column: names[i - 1].clone(), min_px: 2.0, max_px: 16.0 })
                    },
                ));
            }
        }
        LayerKind::Lines => {
            colour_by_rows(&mut out, style, info);
            opacity_row(&mut out, style, Sect::Colour);
            out.push(step(
                Sect::Size,
                "Width",
                format!("{:.1} px", style.stroke_width + 0.5),
                |s| s.stroke_width = (s.stroke_width - 0.5).max(0.0),
                |s| s.stroke_width = (s.stroke_width + 0.5).min(8.0),
            ));
            width_by_rows(&mut out, style.lines.width_by.as_ref(), &info.numeric, false);
        }
        LayerKind::Arcs => {
            let (items, checked) = optional("Line's last vertex", &info.other_layers, style.arcs.dest.as_ref());
            let names = info.other_layers.clone();
            out.push(choice(
                Sect::Type,
                "Destination",
                style.arcs.dest.clone().unwrap_or_else(|| "Line's last vertex".into()),
                items,
                checked,
                move |s, i| s.arcs.dest = (i > 0).then(|| names[i - 1].clone()),
            ));
            if style.arcs.dest.is_none() && info.only_points {
                out.push(note(
                    Sect::Type,
                    "These are points: choose the layer that holds the destination points, or use a line column.",
                ));
            }
            colour_by_rows(&mut out, style, info);
            opacity_row(&mut out, style, Sect::Colour);
            out.push(step(
                Sect::Size,
                "Width",
                format!("{:.1} px", style.stroke_width + 0.5),
                |s| s.stroke_width = (s.stroke_width - 0.5).max(0.0),
                |s| s.stroke_width = (s.stroke_width + 0.5).min(8.0),
            ));
            width_by_rows(&mut out, style.arcs.width_by.as_ref(), &info.numeric, true);
        }
        LayerKind::Labels => {
            let (items, checked) = optional("Feature name", &info.all_cols, style.labels.column.as_ref());
            let names = info.all_cols.clone();
            out.push(choice(
                Sect::Labels,
                "Label column",
                style.labels.column.clone().unwrap_or_else(|| "Feature name".into()),
                items,
                checked,
                move |s, i| s.labels.column = (i > 0).then(|| names[i - 1].clone()),
            ));
            let zoom = |d: f32| {
                move |s: &mut LayerStyle| s.labels.min_zoom = (s.labels.min_zoom + d).clamp(0.0, 20.0)
            };
            out.push(step(Sect::Labels, "Minimum zoom", format!("{:.0}", style.labels.min_zoom), zoom(-1.0), zoom(1.0)));
            let size = |d: f32| move |s: &mut LayerStyle| s.labels.size_px = (s.labels.size_px + d).clamp(8.0, 24.0);
            out.push(step(Sect::Labels, "Text size", format!("{:.0} px", style.labels.size_px), size(-1.0), size(1.0)));
            out.push(choice(
                Sect::Labels,
                "Placement",
                if style.labels.follow_line { "Follow line" } else { "Horizontal" }.into(),
                vec!["Horizontal".into(), "Follow line".into()],
                Some(usize::from(style.labels.follow_line)),
                |s, i| s.labels.follow_line = i == 1,
            ));
            opacity_row(&mut out, style, Sect::Labels);
        }
        LayerKind::Heatmap => {
            let h = &style.heatmap;
            palette_rows(&mut out, Sect::Colour, h.palette, h.reversed, true);
            opacity_row(&mut out, style, Sect::Colour);
            out.push(step(
                Sect::Size,
                "Radius",
                format!("{:.0} px", h.radius_px),
                |s| s.heatmap.radius_px = (s.heatmap.radius_px - 4.0).max(2.0),
                |s| s.heatmap.radius_px = (s.heatmap.radius_px + 4.0).min(120.0),
            ));
            let (items, checked) = optional("None (count)", &info.numeric, h.weight.as_ref());
            let names = info.numeric.clone();
            out.push(choice(
                Sect::Aggregation,
                "Weight",
                h.weight.clone().unwrap_or_else(|| "None (count)".into()),
                items,
                checked,
                move |s, i| s.heatmap.weight = (i > 0).then(|| names[i - 1].clone()),
            ));
            out.push(step(
                Sect::Aggregation,
                "Intensity",
                format!("{:.1}", h.intensity),
                |s| s.heatmap.intensity = (s.heatmap.intensity - 0.2).max(0.1),
                |s| s.heatmap.intensity = (s.heatmap.intensity + 0.2).min(10.0),
            ));
            out.push(step(
                Sect::Aggregation,
                "Threshold",
                format!("{:.2}", h.threshold),
                |s| s.heatmap.threshold = (s.heatmap.threshold - 0.02).max(0.0),
                |s| s.heatmap.threshold = (s.heatmap.threshold + 0.02).min(0.9),
            ));
        }
        LayerKind::Hexagons | LayerKind::Grid => {
            let b = &style.bins;
            palette_rows(&mut out, Sect::Colour, b.palette, b.reversed, false);
            opacity_row(&mut out, style, Sect::Colour);
            out.push(step(
                Sect::Size,
                "Cell size",
                format!("{:.0} px", b.cell_px),
                |s| s.bins.cell_px = (s.bins.cell_px - 4.0).max(8.0),
                |s| s.bins.cell_px = (s.bins.cell_px + 4.0).min(200.0),
            ));
            let vals: Vec<String> = BinValue::ALL.iter().map(|v| v.label().to_string()).collect();
            let vi = BinValue::ALL.iter().position(|v| *v == b.value);
            let first = info.numeric.first().cloned();
            out.push(choice(Sect::Aggregation, "Value", b.value.label().into(), vals, vi, move |s, i| {
                let v = BinValue::ALL[i];
                s.bins.value = v;
                if v == BinValue::Count {
                    s.bins.column = None;
                } else if s.bins.column.is_none() {
                    s.bins.column = first.clone();
                }
            }));
            if b.value != BinValue::Count {
                let names = info.numeric.clone();
                let checked = b.column.as_ref().and_then(|c| names.iter().position(|n| n == c));
                let names2 = names.clone();
                out.push(choice(
                    Sect::Aggregation,
                    "Column",
                    b.column.clone().unwrap_or_else(|| "No numeric column".into()),
                    names,
                    checked,
                    move |s, i| s.bins.column = Some(names2[i].clone()),
                ));
            }
            let mi = Method::ALL.iter().position(|m| *m == b.method);
            out.push(choice(Sect::Aggregation, "Classes", b.method.label().into(), method_items(), mi, |s, i| {
                s.bins.method = Method::ALL[i]
            }));
            out.push(step(
                Sect::Aggregation,
                "Class count",
                b.classes.to_string(),
                |s| s.bins.classes = s.bins.classes.saturating_sub(1).max(5),
                |s| s.bins.classes = (s.bins.classes + 1).min(9),
            ));
        }
        LayerKind::Clusters => {
            opacity_row(&mut out, style, Sect::Colour);
            out.push(step(
                Sect::Aggregation,
                "Radius",
                format!("{:.0} px", style.clusters.radius_px),
                |s| s.clusters.radius_px = (s.clusters.radius_px - 8.0).max(16.0),
                |s| s.clusters.radius_px = (s.clusters.radius_px + 8.0).min(160.0),
            ));
            out.push(note(Sect::Aggregation, "Click a cluster to zoom in."));
        }
    }
    if matches!(style.kind, LayerKind::Auto | LayerKind::Points | LayerKind::Lines | LayerKind::Arcs | LayerKind::Labels) {
        tiling_rows(&mut out, style, info);
    }
    out.push(Row { sect: Sect::Footer, label: "Reset to defaults".into(), ctl: Ctl::Reset });
    out
}

/// `2500` as `2,500`.
pub(crate) fn thousands(n: usize) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Move through `items` from `cur` by `delta`, wrapping.
pub(crate) fn cycle(cur: Option<usize>, len: usize, delta: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let c = cur.unwrap_or(0) as i64;
    (c + i64::from(delta)).rem_euclid(len as i64) as usize
}

/// Move the focus cursor by `delta` over `n` targets, wrapping.
pub(crate) fn move_cursor(cur: usize, n: usize, delta: i32) -> usize {
    cycle(Some(cur), n, delta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> PanelInfo {
        PanelInfo {
            all_cols: vec!["name".into(), "pop".into()],
            numeric: vec!["pop".into()],
            other_layers: vec!["dest".into()],
            only_points: true,
            tiled: true,
        }
    }

    fn style(kind: LayerKind) -> LayerStyle {
        LayerStyle { kind, ..LayerStyle::default() }
    }

    fn sections(rows: &[Row]) -> Vec<Sect> {
        let mut v: Vec<Sect> = Vec::new();
        for r in rows {
            if v.last() != Some(&r.sect) {
                v.push(r.sect);
            }
        }
        v
    }

    #[test]
    fn every_kind_starts_with_type_and_ends_with_reset() {
        for k in LayerKind::ALL {
            let rows = style_rows(&style(k), &info());
            assert_eq!(rows.first().unwrap().sect, Sect::Type, "{k:?}");
            assert!(matches!(rows.last().unwrap().ctl, Ctl::Reset), "{k:?}");
            assert!(rows.iter().filter(|r| r.focusable()).count() >= 2);
        }
    }

    #[test]
    fn sections_are_grouped_in_order_without_repeats() {
        let order = [Sect::Type, Sect::Colour, Sect::Size, Sect::Aggregation, Sect::Labels, Sect::Tiling, Sect::Footer];
        for k in LayerKind::ALL {
            let secs = sections(&style_rows(&style(k), &info()));
            let mut sorted = secs.clone();
            sorted.sort_by_key(|s| order.iter().position(|o| o == s));
            assert_eq!(secs, sorted, "{k:?} sections out of order");
            let mut dedup = secs.clone();
            dedup.dedup();
            let mut uniq = secs.clone();
            uniq.sort_by_key(|s| order.iter().position(|o| o == s));
            uniq.dedup();
            assert_eq!(uniq.len(), dedup.len(), "{k:?} repeats a section");
        }
    }

    #[test]
    fn kinds_show_their_own_sections() {
        let has = |k, s| style_rows(&style(k), &info()).iter().any(|r| r.sect == s);
        assert!(has(LayerKind::Hexagons, Sect::Aggregation));
        assert!(has(LayerKind::Heatmap, Sect::Aggregation));
        assert!(has(LayerKind::Labels, Sect::Labels));
        assert!(!has(LayerKind::Auto, Sect::Labels));
        assert!(has(LayerKind::Points, Sect::Tiling));
        assert!(!has(LayerKind::Heatmap, Sect::Tiling));
        assert!(has(LayerKind::Arcs, Sect::Tiling), "arcs share the budget controls");
    }

    #[test]
    fn choosing_arcs_for_points_picks_a_destination_layer() {
        let rows = style_rows(&style(LayerKind::Auto), &info());
        let Ctl::Choice { apply, .. } = &rows[0].ctl else { panic!("first row is the type") };
        let mut s = LayerStyle::default();
        apply(&mut s, LayerKind::ALL.iter().position(|k| *k == LayerKind::Arcs).unwrap());
        assert_eq!(s.kind, LayerKind::Arcs);
        assert_eq!(s.arcs.dest.as_deref(), Some("dest"));
        apply(&mut s, LayerKind::ALL.iter().position(|k| *k == LayerKind::Labels).unwrap());
        assert_eq!(s.labels.column.as_deref(), Some("name"), "first text column");
    }

    #[test]
    fn steppers_clamp_and_edit_the_style() {
        let rows = style_rows(&style(LayerKind::Heatmap), &info());
        let radius = rows.iter().find(|r| r.label == "Radius").unwrap();
        let Ctl::Step { dec, inc, text } = &radius.ctl else { panic!() };
        assert_eq!(text, "20 px");
        let mut s = style(LayerKind::Heatmap);
        for _ in 0..100 {
            inc(&mut s);
        }
        assert_eq!(s.heatmap.radius_px, 120.0);
        for _ in 0..100 {
            dec(&mut s);
        }
        assert_eq!(s.heatmap.radius_px, 2.0);
    }

    #[test]
    fn colour_by_a_numeric_column_offers_classes_a_categorical_one_top_values() {
        let mut s = style(LayerKind::Points);
        let rows = style_rows(&s, &info());
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Colour by").unwrap().ctl else { panic!() };
        apply(&mut s, 2); // "pop"
        let rows = style_rows(&s, &info());
        assert!(rows.iter().any(|r| r.label == "Class count"));
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Colour by").unwrap().ctl else { panic!() };
        apply(&mut s, 1); // "name"
        let rows = style_rows(&s, &info());
        assert!(rows.iter().any(|r| r.label == "Top values") && !rows.iter().any(|r| r.label == "Class count"));
    }

    #[test]
    fn untiled_layers_explain_instead_of_listing_tile_options() {
        let rows = style_rows(&style(LayerKind::Auto), &PanelInfo { tiled: false, ..info() });
        assert!(!rows.iter().any(|r| r.label == "Detail"));
        assert!(rows.iter().any(|r| matches!(&r.ctl, Ctl::Note(t) if t.contains("full data"))));
    }

    #[test]
    fn arc_budget_note_follows_the_point_budget() {
        let mut s = style(LayerKind::Arcs);
        s.tiling.point_budget = 20_000;
        let rows = style_rows(&s, &info());
        assert!(rows.iter().any(|r| matches!(&r.ctl, Ctl::Note(t) if t.contains("2,500"))), "{:?}",
            rows.iter().filter_map(|r| if let Ctl::Note(t) = &r.ctl { Some(t.clone()) } else { None }).collect::<Vec<_>>());
    }

    #[test]
    fn cursor_and_choice_cycling_wrap() {
        assert_eq!(thousands(2500), "2,500");
        assert_eq!(thousands(12), "12");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!(cycle(Some(2), 3, 1), 0);
        assert_eq!(cycle(Some(0), 3, -1), 2);
        assert_eq!(cycle(None, 4, 1), 1);
        assert_eq!(cycle(Some(0), 0, 1), 0);
        assert_eq!(move_cursor(0, 5, -1), 4);
        assert_eq!(move_cursor(4, 5, 1), 0);
    }
}
