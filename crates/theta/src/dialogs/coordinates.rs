//! Result-local map override. Choosing axes never changes the query or result.
use crate::exec::geo::CoordinateMapping;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, div, px,
};
use std::rc::Rc;
use theta_core::Column;

pub(super) type Apply = Rc<dyn Fn(Option<CoordinateMapping>, &mut Window, &mut App)>;
type Axis = Entity<SelectState<Vec<SharedString>>>;

pub(crate) fn open(
    columns: &[Column],
    mapping: Option<CoordinateMapping>,
    apply: Apply,
    window: &mut Window,
    cx: &mut App,
) {
    let options: Vec<SharedString> =
        columns.iter().enumerate().map(|(i, c)| format!("{} · {}", i + 1, c.name).into()).collect();
    let initial = mapping.or_else(|| CoordinateMapping::from_columns(columns));
    let form = cx.new(|cx| {
        let x =
            cx.new(|cx| SelectState::new(options.clone(), initial.map(|m| IndexPath::new(m.x)), window, cx));
        let y = cx.new(|cx| SelectState::new(options, initial.map(|m| IndexPath::new(m.y)), window, cx));
        let epsg = cx.new(|cx| {
            InputState::new(window, cx).default_value(initial.map_or(4326, |m| m.epsg).to_string())
        });
        let sub = cx.subscribe_in(&epsg, window, |this: &mut Form, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.confirm(window, cx);
            }
        });
        Form { x, y, epsg, error: None, apply, _sub: sub }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.bg(cx.theme().popover).title("Map coordinates").w(px(470.)).child(form.clone())
    });
}

struct Form {
    x: Axis,
    y: Axis,
    epsg: Entity<InputState>,
    error: Option<&'static str>,
    apply: Apply,
    _sub: Subscription,
}

impl Form {
    fn swap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let x = self.x.read(cx).selected_index(cx);
        let y = self.y.read(cx).selected_index(cx);
        self.x.update(cx, |state, cx| state.set_selected_index(y, window, cx));
        self.y.update(cx, |state, cx| state.set_selected_index(x, window, cx));
        self.error = None;
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let x = self.x.read(cx).selected_index(cx);
        let y = self.y.read(cx).selected_index(cx);
        let selected = x
            .zip(y)
            .ok_or("Choose columns for both axes.")
            .and_then(|(x, y)| CoordinateMapping::new(x.row, y.row, &self.epsg.read(cx).value()));
        match selected {
            Ok(mapping) => self.finish(Some(mapping), window, cx),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn finish(&self, mapping: Option<CoordinateMapping>, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        (self.apply)(mapping, window, cx);
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let label =
            |text: &'static str| div().text_size(px(12.)).text_color(theme.muted_foreground).child(text);
        let body = v_flex()
            .gap_3()
            .child(label("Use numeric columns from this result. This replaces the map layers until you choose Automatic."))
            .child(h_flex().gap_2()
                .child(v_flex().min_w_0().flex_1().gap_1().child(label("X: longitude or easting"))
                    .child(Select::new(&self.x).placeholder("Choose column")))
                .child(v_flex().min_w_0().flex_1().gap_1().child(label("Y: latitude or northing"))
                    .child(Select::new(&self.y).placeholder("Choose column"))))
            .child(h_flex().items_end().gap_2()
                .child(v_flex().gap_1().w(px(132.)).child(label("Source EPSG code"))
                    .child(Input::new(&self.epsg)))
                .child(Button::new("map-swap-axes").label("Swap X / Y")
                    .on_click(cx.listener(|this, _, window, cx| this.swap(window, cx)))))
            .child(label("4326 for degrees, 3857 for Web Mercator, or a supported UTM code such as 28356."))
            .when_some(self.error, |d, e| d.child(div().text_size(px(12.)).text_color(theme.danger).child(e)));
        let footer = h_flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("map-automatic")
                    .label("Automatic")
                    .on_click(cx.listener(|this, _, window, cx| this.finish(None, window, cx))),
            )
            .child(
                Button::new("map-coordinate-cancel")
                    .label("Cancel")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("map-coordinate-apply")
                    .primary()
                    .label("Plot points")
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            );
        super::framed(window, body, footer, 190.)
    }
}
