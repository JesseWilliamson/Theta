//! Bottom panel: Results | Messages | Plan | Map | History.

use super::{BottomTab, Workspace};
use crate::actions::*;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use theta_ui::{CHROME_TEXT_SIZE, EmptyState, KeyHint, PANEL_HEADER_HEIGHT, tool_button};

fn fallback(tab: BottomTab, map: &gpui_kit::Entity<super::MapPanel>) -> gpui_kit::AnyElement {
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
        BottomTab::Map => return map.clone().into_any_element(),
        BottomTab::History => EmptyState::new(IconName::Clock, "No history yet")
            .description("Statements you run are kept here so you can run them again."),
    }
    .into_any_element()
}

impl Workspace {
    pub(super) fn show_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_bottom_tab(BottomTab::Map, cx);
        let focus = self.map.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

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
            None => fallback(current, &self.map),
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if tab == BottomTab::Map {
                                    this.show_map(window, cx);
                                } else {
                                    this.set_bottom_tab(tab, cx);
                                }
                            }))
                    })))
                    .child(h_flex().h_full().items_center().child(
                        tool_button("bottom-close", IconName::X, "Close Panel").on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ToggleBottomPanel), cx)
                        }),
                    )),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}
