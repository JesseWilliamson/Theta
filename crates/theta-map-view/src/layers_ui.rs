//! The Layers panel: a popover with the layer list and, below it, the selected layer's style in
//! sections (Type, Colour, Size, Aggregation, Simplification and tiling, Labels). Every change
//! applies to the map at once, so the map is the preview. The rows come from `layer_rows`;
//! this file draws them and lets the keyboard operate them: Up/Down (or k/j in the Helix and Vim
//! keymaps, and Tab/Shift-Tab) move, Left/Right (h/l) change a value, Enter or Space toggles,
//! Escape closes.

use crate::layer_rows::{Ctl, PanelInfo, Row, Sect, cycle, move_cursor, style_rows};
use crate::panel::{MapPanel, Theme, floating, muted_text};
use crate::style::{LayerStyle, tiling_enabled};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, div, hsla, px,
};
use std::rc::Rc;

/// Width of the popover.
const W: f32 = 330.0;
/// Height of the footer (Reset and the key hints), px.
const FOOTER_H: f32 = 56.0;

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
    Title,
    Layer(usize),
    Header(Sect),
    Row(usize),
}

/// The scrolling children for `rows` (the footer row is drawn outside the list).
fn items(n_layers: usize, rows: &[Row]) -> Vec<Item> {
    let mut v = vec![Item::Title];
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
    v_flex()
        .gap_1()
        .pt_2()
        .px_2()
        .child(div().h(px(1.)).bg(t.border))
        .child(div().text_size(px(11.)).font_weight(gpui_kit::FontWeight::MEDIUM).text_color(t.muted_fg).child(title.to_string()))
        .into_any_element()
}

type ApplyFn = Rc<dyn Fn(&mut LayerStyle, usize)>;

fn ring(t: &Theme, focused: bool, d: gpui_kit::Stateful<gpui_kit::Div>) -> gpui_kit::Stateful<gpui_kit::Div> {
    d.border_1().border_color(if focused { t.accent } else { hsla(0.0, 0.0, 0.0, 0.0) }).when(focused, |d| d.bg(t.hover))
}

impl MapPanel {
    /// Apply `f` to the style of the layer being edited and remember the result for the session.
    pub(crate) fn edit(&mut self, f: impl FnOnce(&mut LayerStyle), cx: &mut Context<Self>) {
        let layer = self.sel_layer;
        let mut core = self.core.borrow_mut();
        core.update_style(layer, f);
        if let Some(l) = core.layers.get(layer)
            && let Some(s) = &l.style
        {
            self.saved_styles.insert(l.name.clone(), s.clone());
        }
        drop(core);
        cx.notify();
    }

    /// The edited layer's style, rows and facts.
    fn panel_model(&self) -> (LayerStyle, Vec<Row>, usize, usize) {
        let core = self.core.borrow();
        let n = core.layers.len();
        let sel = self.sel_layer.min(n.saturating_sub(1));
        let style = core.style(sel).clone();
        let stats = core.ls.stats.get(sel).cloned().unwrap_or_default();
        let rt = core.ls.rt.get(sel).cloned().unwrap_or_default();
        let info = PanelInfo {
            all_cols: stats.iter().map(|c| c.name.clone()).collect(),
            numeric: stats.iter().filter(|c| c.numeric).map(|c| c.name.clone()).collect(),
            other_layers: core.layers.iter().enumerate().filter(|(i, _)| *i != sel).map(|(_, l)| l.name.clone()).collect(),
            only_points: rt.only_points,
            tiled: tiling_enabled(&style.tiling, rt.features, rt.vertices),
        };
        (style.clone(), style_rows(&style, &info), sel, n)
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
        self.layers_open = true;
        self.panel_kbd = keyboard;
        let n = self.core.borrow().layers.len();
        self.panel_cursor = n;
        self.layers_scroll.scroll_to_item(0);
        self.menu_close();
        cx.notify();
    }

    /// Handle a key while the panel is open. Returns true when the key was used.
    pub(crate) fn panel_key(&mut self, key: &str, shift: bool, modal: bool, cx: &mut Context<Self>) -> bool {
        let (_, rows, _, n_layers) = self.panel_model();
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
        if dir == 0 && !act {
            return false;
        }
        match stops[cur] {
            Target::Layer(i) => {
                if act {
                    self.toggle_layer(i, cx);
                }
            }
            Target::Row(r) => match &rows[r].ctl {
                Ctl::Step { dec, inc, .. } => {
                    let f = if dir < 0 { dec.clone() } else if dir > 0 { inc.clone() } else { return true };
                    self.edit(|s| f(s), cx);
                }
                Ctl::Choice { items, checked, apply, .. } => {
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
        let (_, rows, _, n_layers) = self.panel_model();
        let n = targets(n_layers, &rows).len();
        self.panel_cursor = self.panel_cursor.min(n.saturating_sub(1));
        cx.notify();
        true
    }

    fn scroll_to_cursor(&self) {
        let (_, rows, _, n_layers) = self.panel_model();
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
        Button::new(id).outline().xsmall().label(current).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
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

    fn stepper(
        &self,
        r: usize,
        text: String,
        dec: Rc<dyn Fn(&mut LayerStyle)>,
        inc: Rc<dyn Fn(&mut LayerStyle)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_1()
            .items_center()
            .child(Button::new(("map-step-dec", r)).ghost().xsmall().label("\u{2212}").on_click(
                cx.listener(move |this, _, _, cx| this.edit(|s| dec(s), cx)),
            ))
            .child(div().min_w(px(52.)).flex().justify_center().text_size(px(12.)).child(text))
            .child(Button::new(("map-step-inc", r)).ghost().xsmall().label("+").on_click(
                cx.listener(move |this, _, _, cx| this.edit(|s| inc(s), cx)),
            ))
            .into_any_element()
    }

    fn control_row(&self, t: &Theme, r: usize, row: &Row, focused: bool, cx: &mut Context<Self>) -> AnyElement {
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
                .child(div().text_size(px(12.)).text_color(t.fg).child(row.label.clone()))
                .into_any_element()
            }
            Ctl::Step { text, dec, inc } => {
                let control = self.stepper(r, text.clone(), dec.clone(), inc.clone(), cx);
                self.labelled(t, r, row, focused, control)
            }
            Ctl::Choice { value, items, checked, apply } => {
                let control = self.dropdown(("map-row-choice", r), value.clone(), items.clone(), *checked, apply.clone(), cx);
                self.labelled(t, r, row, focused, control)
            }
            Ctl::Reset => div().into_any_element(),
        }
    }

    fn labelled(&self, t: &Theme, r: usize, row: &Row, focused: bool, control: AnyElement) -> AnyElement {
        ring(
            t,
            focused,
            h_flex().id(("map-row", r)).h(px(28.)).px_2().gap_2().items_center().rounded(px(4.)),
        )
        .child(div().w(px(96.)).flex_shrink_0().child(muted_text(t, row.label.clone())))
        .child(div().flex_1().min_w_0().flex().justify_end().child(control))
        .into_any_element()
    }

    /// The popover, anchored at the top-right of the map area.
    pub(crate) fn layers_popover(&self, t: &Theme, size: [f64; 2], cx: &mut Context<Self>) -> AnyElement {
        let (_, rows, sel, n_layers) = self.panel_model();
        let stops = targets(n_layers, &rows);
        let cursor = stops.get(self.panel_cursor.min(stops.len().saturating_sub(1))).copied();
        let show_ring = self.panel_kbd;
        let focused = |tg: Target| show_ring && cursor == Some(tg);
        let core = self.core.borrow();
        let layer_info: Vec<(String, bool, usize)> = core
            .layers
            .iter()
            .enumerate()
            .map(|(i, l)| (l.name.clone(), l.visible, core.layer_counts.get(i).copied().unwrap_or(0)))
            .collect();
        drop(core);

        let mut list: Vec<AnyElement> = Vec::new();
        for item in items(n_layers, &rows) {
            list.push(match item {
                Item::Title => div().px_2().py_0p5().child(muted_text(t, "Layers")).into_any_element(),
                Item::Header(s) => section_header(t, s.title()),
                Item::Row(r) => self.control_row(t, r, &rows[r], focused(Target::Row(r)), cx),
                Item::Layer(i) => {
                    let (name, visible, count) = layer_info[i].clone();
                    let c = crate::palette::layer_color(i, true);
                    let swatch = hsla(c.h, c.s, c.l, 1.0);
                    let selected = i == sel;
                    ring(
                        t,
                        focused(Target::Layer(i)),
                        h_flex().id(("map-layer-row", i)).gap_2().items_center().px_2().h(px(26.)).rounded(px(4.)),
                    )
                    .when(selected && !focused(Target::Layer(i)), |d| d.bg(t.hover))
                    .child(
                        div()
                            .id(("map-layer-vis", i))
                            .size(px(14.))
                            .rounded(px(3.))
                            .border_1()
                            .cursor_pointer()
                            .border_color(if visible { t.accent } else { t.border })
                            .bg(if visible { t.accent } else { t.bg })
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_layer(i, cx)))
                            .when(visible, |d| d.child(Icon::new(IconName::Check).size(px(10.)).text_color(t.bg))),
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
                            .child(div().size(px(9.)).rounded_full().flex_shrink_0().bg(swatch))
                            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.fg).child(name))
                            .child(muted_text(t, count.to_string())),
                    )
                    .into_any_element()
                }
            });
        }

        let reset_row = rows.iter().position(|r| matches!(r.ctl, Ctl::Reset));
        let reset_focused = reset_row.is_some_and(|r| focused(Target::Row(r)));
        let hint = if theta_ui::Settings::get(cx).keymap.is_modal() { "Up and Down (or k and j) move, Left and Right change, Esc closes" } else { "Up and Down move, Left and Right change, Esc closes" };
        let max_h = (size[1] - 24.0).max(200.0) as f32;
        floating(
            [(size[0] - (f64::from(W) + 8.0)).max(0.0), 6.0],
            v_flex()
                .w(px(W))
                .max_h(px(max_h))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border)
                .bg(t.popover)
                .shadow_md()
                .occlude()
                .child(
                    v_flex()
                        .id("map-layers-panel")
                        .flex_1()
                        .min_h_0()
                        .p_1()
                        .overflow_y_scroll()
                        .track_scroll(&self.layers_scroll)
                        .max_h(px(max_h - FOOTER_H))
                        .gap_0p5()
                        .children(list),
                )
                .child(
                    v_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .px_2()
                        .py_1p5()
                        .border_t_1()
                        .border_color(t.border)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Button::new("map-reset-style")
                                        .outline()
                                        .xsmall()
                                        .label("Reset to defaults")
                                        .selected(reset_focused)
                                        .on_click(cx.listener(|this, _, _, cx| this.reset_layer_style(cx))),
                                )
                                .child(muted_text(t, "Changes show on the map as you make them.")),
                        )
                        .child(muted_text(t, hint)),
                ),
        )
    }
}
