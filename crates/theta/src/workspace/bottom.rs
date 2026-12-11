//! Bottom panel: Results | Messages | Plan | Map | History.

use super::{BottomTab, Workspace};
use crate::actions::*;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use theta_ui::{CHROME_TEXT_SIZE, EmptyState, KeyHint, PANEL_HEADER_HEIGHT, tool_button};

fn empty_state(tab: BottomTab) -> EmptyState {
    let modk = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    match tab {
        BottomTab::Results => EmptyState::new(IconName::Table, "Run a query to see results")
            .description("Rows returned by a statement appear here.")
            .key_hint(KeyHint::new(&format!("{modk}-enter"))),
        BottomTab::Chart => EmptyState::new(IconName::ChartColumn, "Nothing to chart")
            .description("A result can be shown as a bar, line, area, scatter or pie chart."),
        BottomTab::Messages => EmptyState::new(IconName::MessageSquare, "No messages")
            .description("Notices, warnings and statement outcomes are listed here."),
        BottomTab::Problems => EmptyState::new(IconName::Check, "No problems").description(
            "Syntax errors, unknown names and other findings in the active console are listed here.",
        ),
        BottomTab::Plan => EmptyState::new(IconName::Network, "No query plan")
            .description("Run Explain to see how the database executes a statement.")
            .key_hint(KeyHint::new(&format!("{modk}-e"))),
        BottomTab::Map => EmptyState::new(IconName::Map, "No map data to display")
            .description("Run a query with geometry or numeric latitude and longitude columns."),
        BottomTab::History => EmptyState::new(IconName::Clock, "No history yet")
            .description("Statements you run are kept here so you can run them again."),
    }
}

impl Workspace {
    pub(super) fn render_bottom_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        // Converting here ends the borrow of `self`: an `impl IntoElement` return
        // would capture it and block the other panels built in `render`.
        self.render_bottom_panel_inner(window, cx).into_any_element()
    }

    fn render_bottom_panel_inner(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let current = self.state.bottom_tab;
        let content = match self.bottom_views.get(&current) {
            Some(view) => view.clone().into_any_element(),
            None => empty_state(current).into_any_element(),
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(PANEL_HEADER_HEIGHT + px(2.))
                    .flex_shrink_0()
                    .px_1()
                    .items_end()
                    .justify_between()
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(h_flex().h_full().gap_1().children(BottomTab::ALL.into_iter().map(|tab| {
                        let active = tab == current;
                        h_flex()
                            .id(tab.label())
                            .h_full()
                            .px_2p5()
                            .gap_1p5()
                            .items_center()
                            .cursor_default()
                            .border_b_2()
                            .border_color(if active { theme.ring } else { theme.transparent })
                            .child(
                                Icon::new(Self::icon_for_bottom(tab)).size(px(13.)).text_color(if active {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                }),
                            )
                            .child(
                                div()
                                    .text_size(CHROME_TEXT_SIZE)
                                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                    .text_color(if active {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(tab.label()),
                            )
                            .when_some(
                                (tab == BottomTab::Problems)
                                    .then(|| self.problems.read(cx).len())
                                    .filter(|n| *n > 0),
                                |d, n| {
                                    d.child(
                                        div()
                                            .px_1()
                                            .rounded_full()
                                            .bg(theme.warning.opacity(0.25))
                                            .text_size(px(10.))
                                            .text_color(theme.warning)
                                            .child(n.to_string()),
                                    )
                                },
                            )
                            .when_some((tab == BottomTab::Map).then_some(self.map_badge).flatten(), |d, n| {
                                d.child(
                                    div()
                                        .px_1()
                                        .rounded_full()
                                        .bg(theme.primary.opacity(0.25))
                                        .text_size(px(10.))
                                        .text_color(theme.primary)
                                        .child(n.to_string()),
                                )
                            })
                            .when(!active, |d| d.hover(|s| s.bg(theme.list_hover)))
                            .on_click(cx.listener(move |this, _, _, cx| this.set_bottom_tab(tab, cx)))
                    })))
                    .child(h_flex().h_full().items_center().child(
                        tool_button("bottom-close", IconName::X, "Close Panel").on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ToggleBottomPanel), cx)
                        }),
                    )),
            )
            .when(current == BottomTab::Map, |d| d.children(self.map_coordinates_bar(cx)))
            .child(div().flex_1().min_h_0().child(content))
    }

    fn map_coordinates_bar(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let console = self.consoles.get(&self.active_tab?)?;
        let item = console.results.get(console.active_result)?;
        if item.result.columns.len() < 2 {
            return None;
        }
        let audit = item.geo.as_ref().and_then(|g| g.audit.as_ref());
        let label = if let Some(a) = audit {
            let x = &item.result.columns[a.mapping.x].name;
            let y = &item.result.columns[a.mapping.y].name;
            format!("X: {x} · Y: {y} · EPSG:{}", a.mapping.epsg)
        } else if item.coordinate_mapping.is_some() {
            "Checking coordinates…".into()
        } else {
            "Use Coordinates to choose numeric X and Y columns.".into()
        };
        let theme = cx.theme().clone();
        Some(
            h_flex()
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .flex_shrink_0()
                .border_b_1()
                .border_color(theme.border)
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().child(label))
                .when_some(audit, |d, a| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .when(a.skipped > 0, |d| d.text_color(theme.warning))
                            .child(format!("{} plotted · {} skipped", a.plotted, a.skipped)),
                    )
                })
                .child(
                    Button::new("map-coordinates-open")
                        .label("Coordinates…")
                        .on_click(cx.listener(|this, _, window, cx| this.open_map_coordinates(window, cx))),
                )
                .into_any_element(),
        )
    }
}
