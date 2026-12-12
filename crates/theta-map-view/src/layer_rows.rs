//! The rows of the Layers panel as plain data: which controls a layer's style has, grouped
//! into sections, and what each does to a `LayerStyle`. The panel renders them and the
//! keyboard handler operates the same rows, so a mouse and a keyboard can never disagree.

use crate::classify::Method;
use crate::ramp::PaletteId;
use crate::style::{
    BinValue, ColorBy, ColorScheme, ColorSpec, LayerKind, LayerStyle, RadiusBy, Simplify, TilingMode, WidthBy,
};
use crate::style_picker::colour_spec;
use std::rc::Rc;

/// A group of rows under one heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sect {
    Type,
    Fields,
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
            Sect::Type => "Show",
            Sect::Fields => "Fields",
            Sect::Colour => "Colour",
            Sect::Size => "Size",
            Sect::Aggregation => "Aggregation",
            Sect::Tiling => "Detail and tiling",
            Sect::Labels => "Labels",
            Sect::Footer => "",
        }
    }
}

pub(crate) type Edit = Rc<dyn Fn(&mut LayerStyle)>;
pub(crate) type EditAt = Rc<dyn Fn(&mut LayerStyle, usize)>;

/// Mouse and keyboard input use the same choice indices.
#[derive(Clone)]
pub enum Layout {
    Menu,
    Segments,
    Styles(Rc<[LayerKind]>),
    Ramps { reversed: bool, palettes: Rc<[PaletteId]> },
    Swatches,
}

pub const SWATCHES: [(&str, [u8; 3]); 8] = [
    ("Blue", [39, 102, 239]),
    ("Violet", [132, 78, 212]),
    ("Pink", [211, 62, 137]),
    ("Red", [228, 77, 61]),
    ("Amber", [233, 157, 30]),
    ("Green", [27, 156, 89]),
    ("Teal", [0, 158, 170]),
    ("Slate", [96, 118, 150]),
];

/// What a row's control does.
#[derive(Clone)]
pub(crate) enum Ctl {
    /// A value with minus and plus.
    Step { text: String, adjust: Adjust },
    /// One of several values; `checked` is the current index.
    Choice { layout: Layout, value: String, items: Vec<String>, checked: Option<usize>, apply: EditAt },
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
    fn layout(mut self, mode: Layout) -> Self {
        if let Ctl::Choice { layout, .. } = &mut self.ctl {
            *layout = mode;
        }
        self
    }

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
    /// A name-like field to prefer over a category when labelling.
    pub label: Option<String>,
    /// Names of the other geometry layers (arc destinations).
    pub other_layers: Vec<String>,
    pub geometry: crate::world::Kinds,
    pub has_names: bool,
    /// The layer is drawn from tiles now.
    pub tiled: bool,
}

/// Buttons, arrow keys and typed numbers share the same limits and unit conversions.
#[derive(Clone, Copy)]
pub(crate) enum Change {
    Step(i32),
    Set(f32),
}

impl Change {
    fn value(self, current: f32, step: f32, low: f32, high: f32) -> f32 {
        let next = match self {
            Self::Step(direction) => current + direction as f32 * step,
            Self::Set(value) => value,
        };
        (next.clamp(low, high) * 100.).round() / 100.
    }

    fn budget(self, current: usize) -> usize {
        let next = match self {
            Self::Step(direction) if direction < 0 => current / 2,
            Self::Step(_) => current.saturating_mul(2),
            Self::Set(value) => value.round() as usize,
        };
        next.clamp(500, 500_000)
    }
}

pub(crate) type Adjust = Rc<dyn Fn(&mut LayerStyle, Change)>;

fn step(sect: Sect, label: &str, text: String, adjust: impl Fn(&mut LayerStyle, Change) + 'static) -> Row {
    Row { sect, label: label.into(), ctl: Ctl::Step { text, adjust: Rc::new(adjust) } }
}

fn choice(
    sect: Sect,
    label: &str,
    value: String,
    items: Vec<String>,
    checked: Option<usize>,
    apply: impl Fn(&mut LayerStyle, usize) + 'static,
) -> Row {
    Row {
        sect,
        label: label.into(),
        ctl: Ctl::Choice { layout: Layout::Menu, value, items, checked, apply: Rc::new(apply) },
    }
}

fn shape_choice(label: &str, names: [&str; 2], second: bool, set: fn(&mut LayerStyle, bool)) -> Row {
    let selected = usize::from(second);
    choice(
        Sect::Type,
        label,
        names[selected].into(),
        names.map(str::to_owned).into(),
        Some(selected),
        move |s, i| set(s, i == 1),
    )
    .layout(Layout::Segments)
}

fn toggle(sect: Sect, label: &str, on: bool, flip: impl Fn(&mut LayerStyle) + 'static) -> Row {
    Row { sect, label: label.into(), ctl: Ctl::Toggle { on, flip: Rc::new(flip) } }
}

fn note(sect: Sect, text: impl Into<String>) -> Row {
    Row { sect, label: String::new(), ctl: Ctl::Note(text.into()) }
}

/// A "None" entry followed by `cols`; the index of `current` in it.
fn optional(none: &str, cols: &[String], current: Option<&String>) -> (Vec<String>, Option<usize>) {
    let checked = Some(current.and_then(|c| cols.iter().position(|i| i == c)).map_or(0, |i| i + 1));
    let mut items = vec![none.to_string()];
    items.extend(cols.iter().cloned());
    (items, checked)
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

fn swatches(style: &LayerStyle) -> Row {
    let mut items = vec!["Auto".to_owned()];
    items.extend(SWATCHES.iter().map(|(name, _)| name.to_string()));
    let checked = match style.color {
        ColorSpec::Single(Some(c)) => SWATCHES.iter().position(|(_, rgb)| c == *rgb).map(|i| i + 1),
        _ => Some(0),
    };
    choice(Sect::Colour, "Colour", String::new(), items, checked, |s, i| {
        s.color = ColorSpec::Single(i.checked_sub(1).map(|n| SWATCHES[n].1));
    })
    .layout(Layout::Swatches)
}

fn colour_field(out: &mut Vec<Row>, style: &LayerStyle, info: &PanelInfo) {
    if info.all_cols.is_empty() {
        return;
    }
    let cur = match &style.color {
        ColorSpec::ByColumn(c) => Some(&c.column),
        ColorSpec::Single(_) => None,
    };
    let (items, checked) = optional("Single colour", &info.all_cols, cur);
    let (names, numeric) = (info.all_cols.clone(), info.numeric.clone());
    out.push(choice(
        Sect::Fields,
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
            let numeric = numeric.contains(&column);
            if let Some(by) = by_column(s)
                && matches!(by.scheme, ColorScheme::Numeric { .. }) == numeric
            {
                by.column = column;
            } else {
                s.color = colour_spec(&column, numeric);
            }
        },
    ));
}

fn colour_rows(out: &mut Vec<Row>, style: &LayerStyle) {
    let ColorSpec::ByColumn(by) = &style.color else {
        out.push(swatches(style));
        return;
    };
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
            out.push(step(Sect::Colour, "Class count", classes.to_string(), |s, change| {
                if let Some(c) = by_column(s)
                    && let ColorScheme::Numeric { classes, .. } = &mut c.scheme
                {
                    *classes = change.value(*classes as f32, 1., 5., 9.).round() as usize;
                }
            }));
        }
        ColorScheme::Categorical { top_n } => {
            out.push(step(Sect::Colour, "Top values", top_n.to_string(), |s, change| {
                if let Some(c) = by_column(s)
                    && let ColorScheme::Categorical { top_n, .. } = &mut c.scheme
                {
                    *top_n = change.value(*top_n as f32, 1., 2., 10.).round() as usize;
                }
            }));
        }
    }
    out.push(palette_choice(Sect::Colour, by.palette, by.reversed, false, |s, p| {
        if let Some(c) = by_column(s) {
            c.palette = p;
        }
    }));
    out.push(toggle(Sect::Colour, "Reverse palette", by.reversed, |s| {
        if let Some(c) = by_column(s) {
            c.reversed = !c.reversed;
        }
    }));
}

fn opacity_row(out: &mut Vec<Row>, style: &LayerStyle, sect: Sect) {
    out.push(step(sect, "Opacity", format!("{:.0}%", style.opacity * 100.0), |s, change| {
        s.opacity = change.value(s.opacity * 100., 10., 10., 100.).round() / 100.;
    }));
}

fn range_rows(out: &mut Vec<Row>, min: f32, max: f32) {
    for (name, value, lower) in [("Minimum", min, true), ("Maximum", max, false)] {
        out.push(step(Sect::Size, name, format!("{value} px"), move |s, change| {
            let adjust = |lo: &mut f32, hi: &mut f32, min_cap: f32, max_cap: f32| {
                if lower {
                    *lo = change.value(*lo, 0.5, 0.5, hi.min(min_cap));
                } else {
                    *hi = change.value(*hi, 0.5, *lo, max_cap);
                }
            };
            match s.kind {
                LayerKind::Arcs | LayerKind::Lines => {
                    let by =
                        if s.kind == LayerKind::Arcs { &mut s.arcs.width_by } else { &mut s.lines.width_by };
                    if let Some(r) = by {
                        adjust(&mut r.min_px, &mut r.max_px, 20., 40.);
                    }
                }
                _ => {
                    if let Some(r) = &mut s.points.radius_by {
                        adjust(&mut r.min_px, &mut r.max_px, 40., 60.);
                    }
                }
            }
        }));
    }
}

fn width_field(out: &mut Vec<Row>, style: &LayerStyle, numeric: &[String]) {
    if numeric.is_empty() {
        return;
    }
    let arcs = style.kind == LayerKind::Arcs;
    let current = if arcs { style.arcs.width_by.as_ref() } else { style.lines.width_by.as_ref() };
    let (items, checked) = optional("Fixed", numeric, current.map(|w| &w.column));
    let names = numeric.to_vec();
    out.push(choice(
        Sect::Fields,
        "Width by",
        current.map_or_else(|| "Fixed".into(), |w| w.column.clone()),
        items,
        checked,
        move |s, i| {
            let by = if arcs {
                &mut s.arcs.width_by
            } else {
                s.kind = LayerKind::Lines;
                &mut s.lines.width_by
            };
            if i == 0 {
                *by = None;
            } else if let Some(binding) = by {
                binding.column = names[i - 1].clone();
            } else {
                *by = Some(WidthBy { column: names[i - 1].clone(), min_px: 1., max_px: 8. });
            }
        },
    ));
}

fn width_rows(out: &mut Vec<Row>, style: &LayerStyle) {
    let current = if style.kind == LayerKind::Arcs {
        style.arcs.width_by.as_ref()
    } else {
        style.lines.width_by.as_ref()
    };
    if let Some(by) = current {
        range_rows(out, by.min_px, by.max_px);
    } else {
        out.push(step(Sect::Size, "Width", format!("{} px", style.stroke_width + 0.5), |s, change| {
            s.stroke_width = change.value(s.stroke_width + 0.5, 0.5, 0.5, 8.5) - 0.5
        }));
    }
}

fn palette_choice(
    sect: Sect,
    palette: PaletteId,
    reversed: bool,
    heat: bool,
    apply: impl Fn(&mut LayerStyle, PaletteId) + 'static,
) -> Row {
    let palettes: Rc<[_]> = PaletteId::ALL
        .into_iter()
        .filter(|p| if heat { !p.is_categorical() } else { *p != PaletteId::Thermal || *p == palette })
        .collect();
    let index = palettes.iter().position(|p| *p == palette);
    let items = palettes.iter().map(|p| p.label().to_owned()).collect();
    let choices = palettes.clone();
    choice(sect, "Palette", palette.label().into(), items, index, move |s, i| apply(s, choices[i]))
        .layout(Layout::Ramps { reversed, palettes })
}

fn palette_rows(out: &mut Vec<Row>, sect: Sect, palette: PaletteId, reversed: bool, heat: bool) {
    out.push(palette_choice(sect, palette, reversed, heat, move |s, p| {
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
                format!("No limit on visible {what}.")
            } else {
                format!("Up to {} {what} per view.", thousands(n))
            },
        ));
        if !tl.keep_every_feature {
            out.push(step(s, "Point budget", tl.point_budget.to_string(), |s, change| {
                s.tiling.point_budget = change.budget(s.tiling.point_budget)
            }));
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
        out.push(note(s, "Using the full data at every zoom."));
        return;
    }
    out.push(step(s, "Detail", format!("{} px", tl.detail_px), |s, change| {
        s.tiling.detail_px = change.value(s.tiling.detail_px, 0.2, 0.0, 8.0)
    }));
    let algos: Vec<String> = Simplify::ALL.iter().map(|a| a.label().to_string()).collect();
    let ai = Simplify::ALL.iter().position(|a| *a == tl.simplify);
    out.push(choice(s, "Simplify", tl.simplify.label().into(), algos, ai, |s, i| {
        s.tiling.simplify = Simplify::ALL[i]
    }));
    if info.only_points() {
        out.push(step(s, "Point budget", tl.point_budget.to_string(), |s, change| {
            s.tiling.point_budget = change.budget(s.tiling.point_budget)
        }));
    }
    out.push(toggle(s, "Drop tiny polygons", tl.drop_tiny_polygons, |s| {
        s.tiling.drop_tiny_polygons = !s.tiling.drop_tiny_polygons
    }));
    out.push(toggle(s, "Keep every feature", tl.keep_every_feature, |s| {
        s.tiling.keep_every_feature = !s.tiling.keep_every_feature
    }));
    out.push(toggle(s, "Show tile boundaries", tl.show_boundaries, |s| {
        s.tiling.show_boundaries = !s.tiling.show_boundaries
    }));
}

fn label_size(out: &mut Vec<Row>, style: &LayerStyle) {
    out.push(step(Sect::Labels, "Minimum zoom", style.labels.min_zoom.to_string(), |s, change| {
        s.labels.min_zoom = change.value(s.labels.min_zoom, 1., 0., 20.)
    }));
    out.push(step(Sect::Labels, "Text size", format!("{} px", style.labels.size_px), |s, change| {
        s.labels.size_px = change.value(s.labels.size_px, 1., 8., 24.)
    }));
}

fn size_field(out: &mut Vec<Row>, style: &LayerStyle, info: &PanelInfo) {
    if info.numeric.is_empty() {
        return;
    }
    let cur = style.points.radius_by.as_ref().map(|r| &r.column);
    let (items, checked) = optional("Fixed", &info.numeric, cur);
    let names = info.numeric.clone();
    out.push(choice(
        Sect::Fields,
        "Size by",
        cur.cloned().unwrap_or_else(|| "Fixed".into()),
        items,
        checked,
        move |s, i| {
            if i == 0 {
                s.points.radius_by = None;
            } else if let Some(by) = &mut s.points.radius_by {
                by.column = names[i - 1].clone();
            } else {
                s.points.radius_by = Some(RadiusBy { column: names[i - 1].clone(), min_px: 2., max_px: 16. });
            }
        },
    ));
}

fn label_field(out: &mut Vec<Row>, style: &LayerStyle, info: &PanelInfo) {
    if info.all_cols.is_empty() && !info.has_names && !style.has_labels() {
        return;
    }
    let mut cols = info.all_cols.clone();
    if let Some(label) = &info.label {
        cols.sort_by_key(|c| c != label);
    }
    let named = info.has_names || (style.has_labels() && style.labels.column.is_none());
    let mut items = vec!["Off".to_owned()];
    if named {
        items.push("Feature name".into());
    }
    let offset = items.len();
    let index = if let Some(col) = &style.labels.column {
        cols.iter().position(|c| c == col).map_or(0, |i| i + offset)
    } else {
        usize::from(style.has_labels())
    };
    items.extend(cols.iter().cloned());
    out.push(choice(Sect::Fields, "Label by", items[index].clone(), items, Some(index), move |s, i| {
        if s.kind == LayerKind::Labels {
            s.kind = LayerKind::Auto;
        }
        s.labels.feature_name = named && i == 1;
        s.labels.column = i.checked_sub(offset).map(|n| cols[n].clone());
    }));
}

fn set_pins(s: &mut LayerStyle, pins: bool) {
    if s.points.pins != pins {
        let (from, to) = if pins { (5., 9.) } else { (9., 5.) };
        if s.points.radius_px == from {
            s.points.radius_px = to;
        }
        s.points.pins = pins;
    }
}

/// The rows for a layer with `style`, in display order. The last row is always Reset.
pub(crate) fn style_rows(style: &LayerStyle, info: &PanelInfo) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let drawing = info.drawing(style.kind);
    let choices: Rc<[_]> = info.drawings(style.kind).into();
    let menu = choices.clone();
    let data = info.clone();
    out.push(
        choice(
            Sect::Type,
            "Show",
            info.drawing_name(drawing).into(),
            choices.iter().map(|&k| info.drawing_name(k).to_owned()).collect(),
            choices.iter().position(|k| *k == drawing),
            move |s, i| data.draw_as(s, menu[i]),
        )
        .layout(Layout::Styles(choices)),
    );
    match drawing {
        LayerKind::Points => {
            out.push(shape_choice("Marker", ["Circles", "Pins"], style.points.pins, set_pins));
            let clustered = style.kind == LayerKind::Clusters;
            out.push(toggle(Sect::Type, "Cluster nearby markers", clustered, |s| {
                s.kind = if s.kind == LayerKind::Clusters { LayerKind::Points } else { LayerKind::Clusters };
            }));
            if clustered {
                out.push(step(
                    Sect::Type,
                    "Cluster radius",
                    format!("{} px", style.clusters.radius_px),
                    |s, change| s.clusters.radius_px = change.value(s.clusters.radius_px, 8.0, 16.0, 160.0),
                ));
            }
        }
        LayerKind::Hexagons | LayerKind::Grid => {
            out.push(shape_choice(
                "Cell shape",
                ["Hexagons", "Squares"],
                style.kind == LayerKind::Grid,
                |s, squares| s.kind = if squares { LayerKind::Grid } else { LayerKind::Hexagons },
            ));
        }
        LayerKind::Arcs => {
            let (items, checked) = if info.geometry.lines {
                optional("Line's last vertex", &info.other_layers, style.arcs.dest.as_ref())
            } else {
                (
                    info.other_layers.clone(),
                    info.other_layers.iter().position(|name| Some(name) == style.arcs.dest.as_ref()),
                )
            };
            let lines = info.geometry.lines;
            let names = info.other_layers.clone();
            out.push(choice(
                Sect::Type,
                "Destination",
                style.arcs.dest.clone().unwrap_or_else(|| {
                    if lines { "Line's last vertex".into() } else { "Choose a layer".into() }
                }),
                items,
                checked,
                move |s, i| s.arcs.dest = i.checked_sub(usize::from(lines)).map(|idx| names[idx].clone()),
            ));
            if style.arcs.dest.is_none() && !info.geometry.lines {
                out.push(note(Sect::Type, "Add a destination point layer or choose a line column."));
            }
        }
        _ => {}
    }

    if drawing.can_tile() || drawing == LayerKind::Arcs {
        colour_field(&mut out, style, info);
        match drawing {
            LayerKind::Points => size_field(&mut out, style, info),
            LayerKind::Lines | LayerKind::Arcs => width_field(&mut out, style, &info.numeric),
            _ => {}
        }
    }
    label_field(&mut out, style, info);

    match drawing {
        LayerKind::Auto | LayerKind::Points | LayerKind::Lines | LayerKind::Arcs => {
            colour_rows(&mut out, style);
            opacity_row(&mut out, style, Sect::Colour);
            if drawing == LayerKind::Auto && info.geometry.polygons {
                out.push(toggle(Sect::Colour, "Fill polygons", style.fill, |s| s.fill = !s.fill));
                out.push(step(Sect::Size, "Outline", format!("{} px", style.stroke_width), |s, change| {
                    s.stroke_width = change.value(s.stroke_width, 0.5, 0.0, 8.0)
                }));
            }
            if matches!(drawing, LayerKind::Lines | LayerKind::Arcs) {
                width_rows(&mut out, style);
            } else if drawing == LayerKind::Points {
                if let Some(by) = &style.points.radius_by {
                    range_rows(&mut out, by.min_px, by.max_px);
                } else {
                    out.push(step(
                        Sect::Size,
                        "Radius",
                        format!("{} px", style.points.radius_px),
                        |s, change| s.points.radius_px = change.value(s.points.radius_px, 0.5, 0.5, 40.0),
                    ));
                }
            }
        }
        LayerKind::Heatmap => {
            let h = &style.heatmap;
            palette_rows(&mut out, Sect::Colour, h.palette, h.reversed, true);
            opacity_row(&mut out, style, Sect::Colour);
            out.push(step(Sect::Size, "Radius", format!("{} px", h.radius_px), |s, change| {
                s.heatmap.radius_px = change.value(s.heatmap.radius_px, 4.0, 2.0, 120.0)
            }));
            if !info.numeric.is_empty() {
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
            }
            out.push(step(Sect::Aggregation, "Intensity", h.intensity.to_string(), |s, change| {
                s.heatmap.intensity = change.value(s.heatmap.intensity, 0.2, 0.1, 10.0)
            }));
            out.push(step(Sect::Aggregation, "Threshold", format!("{:.2}", h.threshold), |s, change| {
                s.heatmap.threshold = change.value(s.heatmap.threshold, 0.02, 0.0, 0.9)
            }));
        }
        LayerKind::Hexagons | LayerKind::Grid => {
            let b = &style.bins;
            palette_rows(&mut out, Sect::Colour, b.palette, b.reversed, false);
            opacity_row(&mut out, style, Sect::Colour);
            out.push(step(Sect::Size, "Cell size", format!("{} px", b.cell_px), |s, change| {
                s.bins.cell_px = change.value(s.bins.cell_px, 4.0, 8.0, 200.0)
            }));
            let vals: Vec<String> = BinValue::ALL
                .iter()
                .filter(|v| !info.numeric.is_empty() || **v == BinValue::Count)
                .map(|v| v.label().to_string())
                .collect();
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
            out.push(choice(
                Sect::Aggregation,
                "Classes",
                b.method.label().into(),
                method_items(),
                mi,
                |s, i| s.bins.method = Method::ALL[i],
            ));
            out.push(step(Sect::Aggregation, "Class count", b.classes.to_string(), |s, change| {
                s.bins.classes = change.value(s.bins.classes as f32, 1., 5., 9.).round() as usize
            }));
        }
        LayerKind::Clusters | LayerKind::Labels => unreachable!("mapped to an underlying drawing"),
    }
    if style.has_labels() {
        label_size(&mut out, style);
    }
    if matches!(
        style.kind,
        LayerKind::Auto | LayerKind::Points | LayerKind::Lines | LayerKind::Arcs | LayerKind::Labels
    ) {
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
            label: Some("name".into()),
            other_layers: vec!["dest".into()],
            geometry: crate::world::Kinds { points: true, ..Default::default() },
            has_names: false,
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
        let order = [
            Sect::Type,
            Sect::Fields,
            Sect::Colour,
            Sect::Size,
            Sect::Aggregation,
            Sect::Labels,
            Sect::Tiling,
            Sect::Footer,
        ];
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
        assert!(has(LayerKind::Auto, Sect::Fields));
        assert!(has(LayerKind::Points, Sect::Tiling));
        assert!(!has(LayerKind::Heatmap, Sect::Tiling));
        assert!(has(LayerKind::Arcs, Sect::Tiling), "arcs share the budget controls");
    }

    #[test]
    fn choosing_arcs_for_points_picks_a_destination_layer() {
        let rows = style_rows(&style(LayerKind::Auto), &info());
        let Ctl::Choice { items, apply, .. } = &rows[0].ctl else { panic!("first row is the type") };
        let mut s = LayerStyle::default();
        apply(&mut s, items.iter().position(|k| k == "Arcs").unwrap());
        assert_eq!(s.kind, LayerKind::Arcs);
        assert_eq!(s.arcs.dest.as_deref(), Some("dest"));
        assert!(!items.iter().any(|k| k == "Labels"));
    }

    #[test]
    fn marker_and_bin_shape_switches_keep_bindings_and_highlight_one_gallery_item() {
        let info = info();
        let mut s = LayerStyle { color: colour_spec("pop", true), ..Default::default() };
        s.points.radius_by = Some(RadiusBy { column: "pop".into(), min_px: 2., max_px: 10. });
        let mut expected = s.clone();
        expected.points.pins = true;
        expected.points.radius_px = 9.;
        let rows = style_rows(&s, &info);
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Marker").unwrap().ctl else {
            panic!()
        };
        apply(&mut s, 1);
        assert_eq!(s, expected);
        assert_eq!(info.drawing(s.kind), LayerKind::Points);

        s.kind = LayerKind::Hexagons;
        s.bins.cell_px = 52.;
        let rows = style_rows(&s, &info);
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Cell shape").unwrap().ctl else {
            panic!()
        };
        apply(&mut s, 1);
        assert_eq!(s.kind, LayerKind::Grid);
        assert_eq!(s.bins.cell_px, 52.);
        let rows = style_rows(&s, &info);
        let Ctl::Choice { items, checked: Some(idx), .. } = &rows[0].ctl else { panic!() };
        assert_eq!(items[*idx], "Bins");
        assert!(!items.iter().any(|i| matches!(i.as_str(), "Grid" | "Hexagons" | "Pins")));
    }

    #[test]
    fn marker_switch_adapts_defaults_and_keeps_manual_radii() {
        let mut s = LayerStyle::default();
        set_pins(&mut s, true);
        assert_eq!(s.points.radius_px, 9.);
        set_pins(&mut s, false);
        assert_eq!(s.points.radius_px, 5.);
        s.points.radius_px = 12.;
        set_pins(&mut s, true);
        assert_eq!(s.points.radius_px, 12.);
        set_pins(&mut s, false);
        assert_eq!(s.points.radius_px, 12.);
    }

    #[test]
    fn labels_attach_to_every_drawing_and_can_use_feature_names() {
        let data = PanelInfo { has_names: true, ..info() };
        for kind in LayerKind::ALL {
            let mut s = style(kind);
            let rows = style_rows(&s, &data);
            let Ctl::Choice { items, apply, .. } = &rows.iter().find(|r| r.label == "Label by").unwrap().ctl
            else {
                panic!()
            };
            assert_eq!(items, &["Off", "Feature name", "name", "pop"]);
            apply(&mut s, 1);
            assert!(s.has_labels() && s.labels.feature_name && s.labels.column.is_none());
            assert_eq!(s.kind, if kind == LayerKind::Labels { LayerKind::Auto } else { kind });
            assert!(style_rows(&s, &data).iter().any(|r| r.label == "Text size"));
            apply(&mut s, 2);
            assert_eq!(s.labels.column.as_deref(), Some("name"));
            assert!(!s.labels.feature_name);
            apply(&mut s, 0);
            assert!(!s.has_labels());
            assert!(!style_rows(&s, &data).iter().any(|r| r.label == "Text size"));
        }
    }

    #[test]
    fn clustering_keeps_marker_shape_and_all_field_controls() {
        let mut s = style(LayerKind::Points);
        let data = info();
        let rows = style_rows(&s, &data);
        for (label, index) in [("Marker", 1), ("Colour by", 2), ("Size by", 1), ("Label by", 1)] {
            let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == label).unwrap().ctl else {
                panic!()
            };
            apply(&mut s, index);
        }
        let original = s.clone();
        let Ctl::Toggle { flip, .. } =
            &rows.iter().find(|r| r.label == "Cluster nearby markers").unwrap().ctl
        else {
            panic!()
        };
        flip(&mut s);
        assert_eq!(s.kind, LayerKind::Clusters);
        let clustered = style_rows(&s, &data);
        for label in ["Marker", "Colour by", "Size by", "Label by", "Cluster radius"] {
            assert!(clustered.iter().any(|r| r.label == label));
        }
        flip(&mut s);
        assert_eq!(s, original);
    }

    #[test]
    fn auto_line_layer_switches_to_variable_width_without_changing_colour() {
        let data =
            PanelInfo { geometry: crate::world::Kinds { lines: true, ..Default::default() }, ..info() };
        let mut s = LayerStyle { color: colour_spec("name", false), ..Default::default() };
        let rows = style_rows(&s, &data);
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Width by").unwrap().ctl else {
            panic!()
        };
        apply(&mut s, 1);
        assert_eq!(s.kind, LayerKind::Lines);
        assert_eq!(s.lines.width_by.unwrap().column, "pop");
        assert_eq!(s.color, colour_spec("name", false));
    }

    fn set_number(s: &mut LayerStyle, name: &str, number: f32) {
        let rows = style_rows(s, &info());
        let Ctl::Step { adjust, .. } = &rows.iter().find(|r| r.label == name).unwrap().ctl else {
            panic!("missing numeric control {name}")
        };
        adjust(s, Change::Set(number));
    }

    #[test]
    fn manual_values_use_the_display_units_and_preserve_decimals() {
        let mut s = style(LayerKind::Lines);
        set_number(&mut s, "Width", 3.25);
        assert_eq!(s.stroke_width, 2.75);
        set_number(&mut s, "Opacity", 82.);
        assert_eq!(s.opacity, 0.82);
        set_number(&mut s, "Opacity", 1000.);
        assert_eq!(s.opacity, 1.);
        s.kind = LayerKind::Heatmap;
        set_number(&mut s, "Radius", 35.75);
        let rows = style_rows(&s, &info());
        assert!(rows.iter().any(|r| matches!(&r.ctl, Ctl::Step { text, .. } if text == "35.75 px")));
        set_number(&mut s, "Threshold", -12.);
        assert_eq!(s.heatmap.threshold, 0.);
        set_number(&mut s, "Intensity", 1.25);
        assert_eq!(s.heatmap.intensity, 1.25);
    }

    #[test]
    fn manual_values_respect_budget_integer_and_range_limits() {
        let mut s = style(LayerKind::Points);
        set_number(&mut s, "Point budget", 34567.);
        assert_eq!(s.tiling.point_budget, 34567);
        set_number(&mut s, "Point budget", f32::MAX);
        assert_eq!(s.tiling.point_budget, 500000);
        s.points.radius_by = Some(RadiusBy { column: "pop".into(), min_px: 2., max_px: 11. });
        set_number(&mut s, "Minimum", 19.);
        set_number(&mut s, "Maximum", 1.);
        let range = s.points.radius_by.as_ref().unwrap();
        assert_eq!((range.min_px, range.max_px), (11., 11.));
        s.kind = LayerKind::Hexagons;
        set_number(&mut s, "Class count", 7.7);
        assert_eq!(s.bins.classes, 8);
        set_number(&mut s, "Class count", 77.);
        assert_eq!(s.bins.classes, 9);
    }

    #[test]
    fn steppers_clamp_and_edit_the_style() {
        let rows = style_rows(&style(LayerKind::Heatmap), &info());
        let radius = rows.iter().find(|r| r.label == "Radius").unwrap();
        let Ctl::Step { adjust, text } = &radius.ctl else { panic!() };
        assert_eq!(text, "36 px");
        let mut s = style(LayerKind::Heatmap);
        for _ in 0..100 {
            adjust(&mut s, Change::Step(1));
        }
        assert_eq!(s.heatmap.radius_px, 120.0);
        for _ in 0..100 {
            adjust(&mut s, Change::Step(-1));
        }
        assert_eq!(s.heatmap.radius_px, 2.0);
    }

    #[test]
    fn colour_by_a_numeric_column_offers_classes_a_categorical_one_top_values() {
        let mut s = style(LayerKind::Points);
        let rows = style_rows(&s, &info());
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Colour by").unwrap().ctl else {
            panic!()
        };
        apply(&mut s, 2); // "pop"
        let rows = style_rows(&s, &info());
        assert!(rows.iter().any(|r| r.label == "Class count"));
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Colour by").unwrap().ctl else {
            panic!()
        };
        apply(&mut s, 1); // "name"
        let rows = style_rows(&s, &info());
        assert!(
            rows.iter().any(|r| r.label == "Top values") && !rows.iter().any(|r| r.label == "Class count")
        );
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
        assert!(
            rows.iter().any(|r| matches!(&r.ctl, Ctl::Note(t) if t.contains("2,500"))),
            "{:?}",
            rows.iter()
                .filter_map(|r| if let Ctl::Note(t) = &r.ctl { Some(t.clone()) } else { None })
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn size_by_controls_replace_fixed_radius_and_respect_limits() {
        let mut s = style(LayerKind::Points);
        let rows = style_rows(&s, &info());
        let Ctl::Choice { apply, .. } = &rows.iter().find(|r| r.label == "Size by").unwrap().ctl else {
            panic!()
        };
        apply(&mut s, 1);
        let rows = style_rows(&s, &info());
        assert!(!rows.iter().any(|r| r.label == "Radius"));
        let Ctl::Step { adjust, .. } = &rows.iter().find(|r| r.label == "Maximum").unwrap().ctl else {
            panic!()
        };
        for _ in 0..40 {
            adjust(&mut s, Change::Step(-1));
        }
        let by = s.points.radius_by.as_ref().unwrap();
        assert_eq!(by.min_px, by.max_px);
    }

    #[test]
    fn point_colour_and_label_are_independent() {
        let mut s = style(LayerKind::Points);
        let rows = style_rows(&s, &info());
        let Ctl::Choice { apply: choose, .. } = &rows.iter().find(|r| r.label == "Colour").unwrap().ctl
        else {
            panic!()
        };
        let Ctl::Choice { apply: label, .. } = &rows.iter().find(|r| r.label == "Label by").unwrap().ctl
        else {
            panic!()
        };
        choose(&mut s, 2);
        label(&mut s, 1);
        assert_eq!(s.color, ColorSpec::Single(Some(SWATCHES[1].1)));
        assert_eq!(s.labels.column.as_deref(), Some("name"));
        assert_eq!(s.kind, LayerKind::Points);
        let rows = style_rows(&s, &info());
        assert!(rows.iter().any(|r| r.label == "Text size"));
        choose(&mut s, 0);
        label(&mut s, 0);
        assert_eq!(s.color, ColorSpec::Single(None));
        assert_eq!(s.labels.column, None);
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
