//! The Data layers sidebar lists layers above the selected layer’s style
//! sections (Type, Colour, Size, Aggregation, Simplification and tiling, Labels). Every change
//! applies to the map at once, so the map is the preview. The rows come from `layer_rows`;
//! this file draws them and lets the keyboard operate them: Up/Down (or k/j in the Helix and Vim
//! keymaps, and Tab/Shift-Tab) move, Left/Right (h/l) change a value, Enter or Space toggles,
//! Escape closes.

use crate::layer_rows::{
    Adjust, Change, Ctl, Layout, PanelInfo, Row, SWATCHES, Sect, cycle, move_cursor, style_rows, thousands,
};
use crate::panel::{MapPanel, Theme, muted_text};
use crate::style::{ColorSpec, LayerKind, LayerStyle};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, IndentInline, Input, InputEvent, InputState, OutdentInline};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, hsla, px,
    rgb,
};
use std::rc::Rc;

pub(crate) struct NumberEditor {
    row: usize,
    layer: usize,
    input: Entity<InputState>,
    adjust: Adjust,
    _events: Subscription,
}

fn number_text(text: &str) -> &str {
    let text = text.trim();
    text.strip_suffix("px").or_else(|| text.strip_suffix('%')).unwrap_or(text).trim()
}

fn parse_number(text: &str) -> Option<f32> {
    number_text(text).parse::<f32>().ok().filter(|v| v.is_finite())
}

/// What the cursor can stand on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// A layer in the list.
    Layer(usize),
    /// A control row (index into the rows).
    Row(usize),
}

/// One child of the scrolling list, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Layer(usize),
    Header(Sect),
    Row(usize),
}

/// The scrolling children for `rows` (the footer row is drawn outside the list).
fn items(n_layers: usize, rows: &[Row]) -> Vec<Item> {
    let mut v = Vec::new();
    v.extend((0..n_layers).map(Item::Layer));
    let mut last = None;
    for (i, r) in rows.iter().enumerate() {
        if r.sect == Sect::Footer {
            continue;
        }
        if last != Some(r.sect) {
            v.push(Item::Header(r.sect));
            last = Some(r.sect);
        }
        v.push(Item::Row(i));
    }
    v
}

/// The cursor's stops: every layer, then every focusable row (Reset included).
pub(crate) fn targets(n_layers: usize, rows: &[Row]) -> Vec<Target> {
    let mut v: Vec<Target> = (0..n_layers).map(Target::Layer).collect();
    v.extend(rows.iter().enumerate().filter(|(_, r)| r.focusable()).map(|(i, _)| Target::Row(i)));
    v
}

fn section_header(t: &Theme, title: &str) -> AnyElement {
    h_flex()
        .px_2()
        .pt_2()
        .pb_1()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.fg)
                .child(title.to_owned()),
        )
        .child(div().flex_1().h(px(1.)).bg(t.border))
        .into_any_element()
}

fn layer_icon(kind: LayerKind) -> IconName {
    match kind {
        LayerKind::Auto => IconName::Shapes,
        LayerKind::Points => IconName::ChartScatter,
        LayerKind::Lines => IconName::ChartLine,
        LayerKind::Heatmap => IconName::Flame,
        LayerKind::Hexagons => IconName::Hexagon,
        LayerKind::Grid => IconName::Grid3x3,
        LayerKind::Clusters => IconName::Waypoints,
        LayerKind::Arcs => IconName::Spline,
        LayerKind::Labels => IconName::Type,
    }
}

fn colour([r, g, b]: [u8; 3]) -> gpui_kit::Hsla {
    rgb(u32::from_be_bytes([0, r, g, b])).into()
}

fn preview(t: &Theme, layout: &Layout, i: usize, name: &str, active: bool) -> AnyElement {
    let ink = if active { t.accent } else { t.fg };
    let label = div()
        .text_size(px(10.))
        .truncate()
        .text_color(ink)
        .when(active, |d| d.font_weight(FontWeight::SEMIBOLD))
        .child(name.to_owned());
    match layout {
        Layout::Styles(kinds) => v_flex()
            .items_center()
            .gap_0p5()
            .w_full()
            .overflow_hidden()
            .child(crate::style_preview::sample(kinds[i]))
            .child(label)
            .into_any_element(),
        Layout::Segments => label.into_any_element(),
        Layout::Swatches if i == 0 => label.into_any_element(),
        Layout::Swatches => {
            div().size(px(16.)).rounded_full().bg(colour(SWATCHES[i - 1].1)).into_any_element()
        }
        Layout::Ramps { reversed, palettes } => {
            let palette = palettes[i];
            v_flex()
                .items_center()
                .gap_1()
                .w_full()
                .px_2()
                .child(h_flex().w_full().h(px(7.)).rounded(px(2.)).overflow_hidden().children(
                    palette.classes(16, *reversed).into_iter().map(|c| div().flex_1().h_full().bg(colour(c))),
                ))
                .child(label)
                .into_any_element()
        }
        Layout::Menu => unreachable!("a menu uses the column picker"),
    }
}

type ApplyFn = Rc<dyn Fn(&mut LayerStyle, usize)>;

fn ring(t: &Theme, focused: bool, d: gpui_kit::Stateful<gpui_kit::Div>) -> gpui_kit::Stateful<gpui_kit::Div> {
    d.flex_shrink_0()
        .border_1()
        .border_color(if focused { t.accent } else { hsla(0.0, 0.0, 0.0, 0.0) })
        .when(focused, |d| d.bg(t.hover))
}

impl MapPanel {
    /// Apply `f` to the style of the layer being edited and remember the result for the session.
    pub(crate) fn edit(&mut self, f: impl FnOnce(&mut LayerStyle), cx: &mut Context<Self>) {
        let layer = self.sel_layer;
        let mut core = self.core.borrow_mut();
        core.update_style(layer, |style| {
            if style.kind == LayerKind::Labels {
                style.labels.feature_name = style.labels.column.is_none();
                style.kind = LayerKind::Auto;
            }
            f(style);
        });
        if let Some(l) = core.layers.get(layer)
            && let Some(s) = &l.style
        {
            self.saved_styles.insert(l.name.clone(), s.clone());
        }
        drop(core);
        cx.notify();
    }

    /// The edited layer's style, rows and facts.
    fn panel_model(&self) -> (Vec<Row>, usize, usize) {
        let core = self.core.borrow();
        let n = core.layers.len();
        let sel = self.sel_layer.min(n.saturating_sub(1));
        let style = core.style(sel);
        let stats = core.ls.stats.get(sel).map(Vec::as_slice).unwrap_or_default();
        let rt = core.ls.rt.get(sel);
        let info = PanelInfo {
            all_cols: stats.iter().filter(|c| c.non_null > 0).map(|c| c.name.clone()).collect(),
            numeric: stats.iter().filter(|c| c.numeric).map(|c| c.name.clone()).collect(),
            label: stats.iter().find(|c| c.label).map(|c| c.name.clone()),
            other_layers: core
                .layers
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != sel)
                .map(|(_, l)| l.name.clone())
                .collect(),
            point_count: rt.map_or(0, |r| r.point_count),
            feature_count: rt.map_or(0, |r| r.feature_count),
            geometry: rt.map(|r| r.kinds).unwrap_or_default(),
            has_names: rt.is_some_and(|r| r.has_names),
        };
        (style_rows(style, &info), sel, n)
    }

    /// Put the edited layer back to its automatic style and forget what was remembered.
    pub(crate) fn reset_layer_style(&mut self, cx: &mut Context<Self>) {
        let layer = self.sel_layer;
        let mut core = self.core.borrow_mut();
        if let Some(l) = core.layers.get(layer) {
            self.saved_styles.remove(&l.name);
        }
        core.reset_style(layer);
        drop(core);
        cx.notify();
    }

    fn toggle_layer(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(l) = self.core.borrow_mut().layers.get_mut(i) {
            l.visible = !l.visible;
        }
        cx.notify();
    }

    /// Open the panel with the cursor on the Type control.
    pub(crate) fn open_layers(&mut self, keyboard: bool, cx: &mut Context<Self>) {
        let n = self.core.borrow().layers.len();
        if n == 0 {
            return;
        }
        self.sel_layer = self.sel_layer.min(n - 1);
        self.layers_open = true;
        self.panel_kbd = keyboard;
        self.panel_cursor = n;
        self.layers_scroll.scroll_to_item(0);
        self.menu_close();
        cx.notify();
    }

    /// Handle a key while the panel is open. Returns true when the key was used.
    pub(crate) fn panel_key(
        &mut self,
        key: &str,
        shift: bool,
        modal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (rows, _, n_layers) = self.panel_model();
        let stops = targets(n_layers, &rows);
        if stops.is_empty() {
            return false;
        }
        let cur = self.panel_cursor.min(stops.len() - 1);
        let go = |d: i32| move_cursor(cur, stops.len(), d);
        let new = match key {
            "up" => Some(go(-1)),
            "k" if modal => Some(go(-1)),
            "tab" if shift => Some(go(-1)),
            "down" => Some(go(1)),
            "j" if modal => Some(go(1)),
            "tab" => Some(go(1)),
            "home" => Some(0),
            "end" => Some(stops.len() - 1),
            _ => None,
        };
        self.panel_kbd = true;
        if let Some(i) = new {
            self.panel_cursor = i;
            if let Target::Layer(l) = stops[i] {
                self.sel_layer = l;
            }
            self.scroll_to_cursor();
            cx.notify();
            return true;
        }
        let dir = match key {
            "left" => -1,
            "h" if modal => -1,
            "right" => 1,
            "l" if modal => 1,
            _ => 0,
        };
        let act = matches!(key, "enter" | "space");
        let typed = key.len() == 1 && (key.as_bytes()[0].is_ascii_digit() || key == ".");
        if dir == 0
            && !act
            && !(typed && matches!(stops[cur], Target::Row(r) if matches!(rows[r].ctl, Ctl::Step { .. })))
        {
            return false;
        }
        match stops[cur] {
            Target::Layer(i) => {
                if act {
                    self.toggle_layer(i, cx);
                }
            }
            Target::Row(r) => match &rows[r].ctl {
                Ctl::Step { text, adjust } => {
                    if dir == 0 {
                        self.start_number(
                            r,
                            if typed { key } else { text },
                            !typed,
                            adjust.clone(),
                            window,
                            cx,
                        );
                        return true;
                    }
                    self.edit(|s| adjust(s, Change::Step(dir)), cx);
                }
                Ctl::Choice { items, checked, apply, .. } => {
                    if items.is_empty() {
                        return true;
                    }
                    let d = if dir == 0 { 1 } else { dir };
                    let idx = cycle(*checked, items.len(), d);
                    let apply = apply.clone();
                    self.edit(|s| apply(s, idx), cx);
                }
                Ctl::Toggle { flip, .. } => {
                    let f = flip.clone();
                    self.edit(|s| f(s), cx);
                }
                Ctl::Reset => {
                    if act {
                        self.reset_layer_style(cx);
                    }
                }
                Ctl::Note(_) => {}
            },
        }
        // The rows changed shape (a new kind has other rows): keep the cursor on a real stop.
        let (rows, _, n_layers) = self.panel_model();
        let n = targets(n_layers, &rows).len();
        self.panel_cursor = self.panel_cursor.min(n.saturating_sub(1));
        cx.notify();
        true
    }

    fn scroll_to_cursor(&self) {
        let (rows, _, n_layers) = self.panel_model();
        let stops = targets(n_layers, &rows);
        let Some(stop) = stops.get(self.panel_cursor.min(stops.len().saturating_sub(1))) else { return };
        let list = items(n_layers, &rows);
        let want = match *stop {
            Target::Layer(i) => Item::Layer(i),
            Target::Row(r) => Item::Row(r),
        };
        if let Some(ix) = list.iter().position(|i| *i == want) {
            // Show the section heading with its first row.
            let ix = if matches!(list.get(ix.wrapping_sub(1)), Some(Item::Header(_))) { ix - 1 } else { ix };
            self.layers_scroll.scroll_to_item(ix);
        }
    }

    fn dropdown(
        &self,
        id: (&'static str, usize),
        current: String,
        items: Vec<String>,
        checked: Option<usize>,
        apply: ApplyFn,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity().downgrade();
        Button::new(id)
            .outline()
            .xsmall()
            .label(current)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (i, name) in items.iter().enumerate() {
                    let (e, f) = (entity.clone(), apply.clone());
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(checked == Some(i)).on_click(
                        move |_, _, cx| {
                            e.update(cx, |this, cx| this.edit(|s| f(s, i), cx)).ok();
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn start_number(
        &mut self,
        row: usize,
        text: &str,
        select: bool,
        adjust: Adjust,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = number_text(text).to_owned();
        let end = text.len();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let events = cx.subscribe_in(&input, window, |this, source, event, window, cx| {
            if this.number_editor.as_ref().is_none_or(|e| &e.input != source) {
                return;
            }
            match event {
                InputEvent::Blur => this.commit_number(cx),
                InputEvent::PressEnter { .. } => {
                    this.commit_number(cx);
                    window.focus(&this.focus_handle(cx), cx);
                }
                InputEvent::Change => cx.notify(),
                InputEvent::Focus => {}
            }
        });
        self.number_editor =
            Some(NumberEditor { row, layer: self.sel_layer, input: input.clone(), adjust, _events: events });
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            if select {
                state.select_all(window, cx);
            } else {
                state.set_selected_range(end..end, cx);
            }
        });
        cx.notify();
    }

    fn commit_number(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.number_editor.take() else { return };
        if editor.layer == self.sel_layer
            && let Some(value) = parse_number(&editor.input.read(cx).value())
        {
            self.edit(|s| (editor.adjust)(s, Change::Set(value)), cx);
        }
        cx.notify();
    }

    fn tab_from_number(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_number(cx);
        self.panel_key("tab", backwards, false, window, cx);
        window.focus(&self.focus_handle(cx), cx);
        cx.stop_propagation();
    }

    fn stepper(
        &self,
        t: &Theme,
        r: usize,
        text: String,
        adjust: Adjust,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dec = adjust.clone();
        let inc = adjust.clone();
        let value = if let Some(editor) =
            self.number_editor.as_ref().filter(|e| e.row == r && e.layer == self.sel_layer)
        {
            let valid = parse_number(&editor.input.read(cx).value()).is_some();
            div()
                .w(px(72.))
                .h(px(22.))
                .flex()
                .items_center()
                .border_1()
                .rounded(px(3.))
                .border_color(if valid { t.accent } else { t.warning })
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.number_editor = None;
                    cx.notify();
                    cx.stop_propagation();
                    window.focus(&this.focus_handle(cx), cx);
                }))
                .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                    this.tab_from_number(false, window, cx);
                }))
                .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                    this.tab_from_number(true, window, cx);
                }))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.commit_number(cx)))
                .child(
                    Input::new(&editor.input)
                        .xsmall()
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                )
                .into_any_element()
        } else {
            div()
                .id(("map-step-value", r))
                .w(px(72.))
                .h(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .cursor_text()
                .border_1()
                .rounded(px(3.))
                .border_color(t.border)
                .bg(t.bg)
                .hover(|d| d.border_color(t.accent))
                .child(text.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    let (rows, _, count) = this.panel_model();
                    if let Some(i) = targets(count, &rows).iter().position(|item| *item == Target::Row(r)) {
                        this.panel_cursor = i;
                    }
                    this.start_number(r, &text, true, adjust.clone(), window, cx);
                }))
                .into_any_element()
        };
        h_flex()
            .gap_1()
            .items_center()
            .child(
                Button::new(("map-step-dec", r))
                    .ghost()
                    .xsmall()
                    .label("−")
                    .on_click(cx.listener(move |this, _, _, cx| this.edit(|s| dec(s, Change::Step(-1)), cx))),
            )
            .child(value)
            .child(
                Button::new(("map-step-inc", r))
                    .ghost()
                    .xsmall()
                    .label("+")
                    .on_click(cx.listener(move |this, _, _, cx| this.edit(|s| inc(s, Change::Step(1)), cx))),
            )
            .into_any_element()
    }

    fn control_row(
        &self,
        t: &Theme,
        r: usize,
        row: &Row,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &row.ctl {
            Ctl::Note(text) => div().px_2().py_0p5().child(muted_text(t, text.clone())).into_any_element(),
            Ctl::Toggle { on, flip } => {
                let (on, flip) = (*on, flip.clone());
                ring(
                    t,
                    focused,
                    h_flex()
                        .id(("map-row-toggle", r))
                        .gap_2()
                        .items_center()
                        .px_2()
                        .h(px(26.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.panel_kbd = false;
                            this.edit(|s| flip(s), cx)
                        })),
                )
                .child(
                    div()
                        .size(px(14.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(if on { t.accent } else { t.border })
                        .bg(if on { t.accent } else { t.bg })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(on, |d| d.child(Icon::new(IconName::Check).size(px(10.)).text_color(t.bg))),
                )
                .child(div().text_size(px(11.)).text_color(t.fg).child(row.label.clone()))
                .into_any_element()
            }
            Ctl::Step { text, adjust } => {
                let control = self.stepper(t, r, text.clone(), adjust.clone(), cx);
                self.labelled(t, r, row, focused, control)
            }
            Ctl::Choice { layout: Layout::Menu, value, items, checked, apply } => {
                let control = self.dropdown(
                    ("map-row-choice", r),
                    value.clone(),
                    items.clone(),
                    *checked,
                    apply.clone(),
                    cx,
                );
                self.labelled(t, r, row, focused, control)
            }
            Ctl::Choice { layout, items, checked, apply, .. } => {
                let (columns, height) = match layout {
                    Layout::Segments => (2, 24.),
                    Layout::Ramps { .. } => (3, 34.),
                    Layout::Swatches => (9, 27.),
                    Layout::Styles(kinds) => (if kinds.len() == 4 { 4 } else { 3 }, 44.),
                    Layout::Menu => unreachable!(),
                };
                let mut grid = v_flex().id(("map-options", r)).gap_1().px_1().py_0p5().rounded(px(5.));
                for (row, chunk) in items.chunks(columns).enumerate() {
                    let mut line = h_flex().gap_1().flex_shrink_0();
                    for (col, name) in chunk.iter().enumerate() {
                        let i = row * columns + col;
                        let active = Some(i) == *checked;
                        let apply = apply.clone();
                        line = line.child(
                            div()
                                .id(("map-option", r * 16 + i))
                                .flex_1()
                                .min_w_0()
                                .h(px(height))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_1()
                                .bg(if active { t.accent.opacity(0.12) } else { t.bg })
                                .border_color(if active { t.accent } else { t.border })
                                .hover(|d| d.border_color(t.accent))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.panel_kbd = false;
                                    this.edit(|s| apply(s, i), cx)
                                }))
                                .child(preview(t, layout, i, name, active)),
                        );
                    }
                    for _ in chunk.len()..columns {
                        line = line
                            .child(div().flex_1().min_w_0().border_1().border_color(hsla(0., 0., 0., 0.)));
                    }
                    grid = grid.child(line);
                }
                ring(t, focused, grid).into_any_element()
            }
            Ctl::Reset => div().into_any_element(),
        }
    }

    fn labelled(&self, t: &Theme, r: usize, row: &Row, focused: bool, control: AnyElement) -> AnyElement {
        ring(t, focused, h_flex().id(("map-row", r)).h(px(28.)).px_2().gap_2().items_center().rounded(px(4.)))
            .child(div().w(px(106.)).flex_shrink_0().child(muted_text(t, row.label.clone())))
            .child(div().flex_1().min_w_0().flex().justify_end().overflow_hidden().child(control))
            .into_any_element()
    }

    pub(crate) fn layers_sidebar(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (rows, sel, n_layers) = self.panel_model();
        let stops = targets(n_layers, &rows);
        let cursor = stops.get(self.panel_cursor.min(stops.len().saturating_sub(1))).copied();
        let show_ring = self.panel_kbd;
        let focused = |tg: Target| show_ring && cursor == Some(tg);

        let mut list: Vec<AnyElement> = Vec::new();
        let layers_heading = h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(38.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(t.border)
            .child(Icon::new(IconName::Layers).size(px(15.)).text_color(t.muted_fg))
            .child(
                div()
                    .text_color(t.fg)
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Data layers"),
            )
            .child(muted_text(t, n_layers.to_string()))
            .child(div().flex_1())
            .child(
                Button::new("map-layer-close")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::Close))
                    .tooltip("Close layers (Esc)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.layers_open = false;
                        cx.notify();
                    })),
            );

        for item in items(n_layers, &rows) {
            list.push(match item {
                Item::Header(s) => section_header(t, s.title()),
                Item::Row(r) => self.control_row(t, r, &rows[r], focused(Target::Row(r)), cx),
                Item::Layer(i) => {
                    let core = self.core.borrow();
                    let name = core.layers[i].name.clone();
                    let visible = core.layers[i].visible;
                    let count = core.layer_counts.get(i).copied().unwrap_or(0);
                    let kind = core.kind(i);
                    let swatch = match &core.style(i).color {
                        ColorSpec::Single(Some(c)) => colour(*c),
                        _ => colour(crate::layers::default_rgb(i, core.ls.dark)),
                    };
                    drop(core);
                    let selected = i == sel;
                    ring(
                        t,
                        focused(Target::Layer(i)),
                        h_flex()
                            .id(("map-layer-row", i))
                            .gap_2()
                            .items_center()
                            .px_2()
                            .h(px(28.))
                            .rounded(px(4.)),
                    )
                    .when(selected && !focused(Target::Layer(i)), |d| d.bg(t.accent.opacity(0.1)))
                    .child(
                        Button::new(("map-layer-vis", i))
                            .ghost()
                            .xsmall()
                            .icon(
                                Icon::new(if visible { IconName::Eye } else { IconName::EyeOff })
                                    .size(px(14.)),
                            )
                            .tooltip(if visible { "Hide layer" } else { "Show layer" })
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_layer(i, cx))),
                    )
                    .child(
                        h_flex()
                            .id(("map-layer", i))
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sel_layer = i;
                                this.panel_kbd = false;
                                this.panel_cursor = i;
                                cx.notify();
                            }))
                            .child(Icon::new(layer_icon(kind)).size(px(14.)).text_color(if visible {
                                swatch
                            } else {
                                t.muted_fg
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(t.fg)
                                    .child(name),
                            )
                            .child(muted_text(t, thousands(count))),
                    )
                    .into_any_element()
                }
            });
        }

        let reset_row = rows.iter().position(|r| matches!(r.ctl, Ctl::Reset));
        let reset_focused = reset_row.is_some_and(|r| focused(Target::Row(r)));
        v_flex()
            .id("map-layers-sidebar")
            .absolute()
            .top(px(0.))
            .right(px(0.))
            .occlude()
            .w(gpui_kit::relative(0.32))
            .min_w(px(300.))
            .max_w(px(408.))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(t.border)
            .bg(t.popover)
            .child(layers_heading)
            .child(
                v_flex()
                    .id("map-layers-panel")
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .overflow_y_scroll()
                    .track_scroll(&self.layers_scroll)
                    .gap_1()
                    .children(list.into_iter().map(|item| div().flex_shrink_0().child(item))),
            )
            .child(
                v_flex().flex_shrink_0().gap_1().px_2().py_1p5().border_t_1().border_color(t.border).child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("map-reset-style")
                                .outline()
                                .xsmall()
                                .icon(Icon::new(IconName::RotateCcw))
                                .label("Reset layer")
                                .selected(reset_focused)
                                .on_click(cx.listener(|this, _, _, cx| this.reset_layer_style(cx))),
                        )
                        .child(div().flex_1())
                        .child(muted_text(t, "↑↓ Move   ←→ Edit   Esc Close")),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::parse_number;

    #[test]
    fn numeric_text_accepts_display_units_and_rejects_invalid_input() {
        assert_eq!(parse_number(" 5.25 px "), Some(5.25));
        assert_eq!(parse_number("79%"), Some(79.));
        assert_eq!(parse_number(".45"), Some(0.45));
        for invalid in ["", "%", "0.2.4", "NaN", "inf", "-inf", "1e99", "27pt"] {
            assert_eq!(parse_number(invalid), None);
        }
    }
}
