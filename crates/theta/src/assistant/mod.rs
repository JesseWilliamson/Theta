//! Opt-in ACP chat for SQL questions. Prompts and responses live only in this dialog.

mod protocol;

use crate::runtime;
use crate::workspace::Workspace;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity,
    Window, div, px,
};
use protocol::{AgentConfig, Event, MAX_PROMPT, Request};
use tokio::sync::mpsc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Disconnected,
    Connecting,
    Ready,
    Working,
    Cancelling,
}

struct AssistantView {
    workspace: WeakEntity<Workspace>,
    executable: Entity<InputState>,
    args: Entity<InputState>,
    prompt: Entity<InputState>,
    selection: Option<String>,
    worker: Option<runtime::Spawned<()>>,
    requests: Option<mpsc::Sender<Request>>,
    state: State,
    status: String,
    is_error: bool,
    reply: String,
    previous_prompt: String,
    _enter: Subscription,
}

impl Drop for AssistantView {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

pub(crate) fn open(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        let executable =
            cx.new(|cx| InputState::new(window, cx).placeholder("Absolute path to the ACP agent"));
        let args =
            cx.new(|cx| InputState::new(window, cx).placeholder("[\"--acp\"] (if required by the agent)"));
        let prompt =
            cx.new(|cx| InputState::new(window, cx).placeholder("E.g. Explain the join in this query"));
        let enter = cx.subscribe_in(
            &prompt,
            window,
            |view: &mut AssistantView, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    view.send_prompt(window, cx);
                }
            },
        );
        AssistantView {
            workspace,
            executable,
            args,
            prompt,
            selection: None,
            worker: None,
            requests: None,
            state: State::Disconnected,
            status: "Not connected".into(),
            is_error: false,
            reply: String::new(),
            previous_prompt: String::new(),
            _enter: enter,
        }
    });
    let shown = view.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .bg(cx.theme().popover)
            .title("AI Assistant (ACP)")
            .w(px(670.))
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .child(shown.clone())
    });
    window.defer(cx, move |window, cx| {
        view.read(cx).executable.clone().update(cx, |input, cx| input.focus(window, cx));
    });
}

impl AssistantView {
    fn status(&mut self, text: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        self.status = text.into();
        self.is_error = is_error;
        cx.notify();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if self.state != State::Disconnected {
            return;
        }
        let executable = self.executable.read(cx).value();
        let args = self.args.read(cx).value();
        let config = match AgentConfig::new(&executable, &args) {
            Ok(config) => config,
            Err(e) => return self.status(e.to_string(), true, cx),
        };
        let (tx_request, rx_request) = mpsc::channel(4);
        let (tx_event, mut rx_event) = mpsc::channel(32);
        self.state = State::Connecting;
        self.reply.clear();
        self.previous_prompt.clear();
        self.status("Starting local ACP agent…", false, cx);
        self.requests = Some(tx_request.clone());
        self.worker = Some(runtime::spawn(protocol::run(config, rx_request, tx_event)));
        cx.spawn(async move |view, cx| {
            while let Some(event) = rx_event.recv().await {
                let active = view.update(cx, |this, cx| {
                    // Stop/reconnect may occur before the old background events drain.
                    if !this.requests.as_ref().is_some_and(|tx| tx.same_channel(&tx_request)) {
                        return false;
                    }
                    this.event(event, cx);
                    true
                });
                if !matches!(active, Ok(true)) {
                    return;
                }
            }
            view.update(cx, |this, cx| {
                if this.requests.as_ref().is_some_and(|tx| tx.same_channel(&tx_request)) {
                    this.event(Event::Disconnected("The ACP agent stopped.".into()), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Ready => {
                self.state = State::Ready;
                self.status("Ready", false, cx);
            }
            Event::Chunk(text) => {
                self.reply.push_str(&text);
                cx.notify();
            }
            Event::Finished(reason) => {
                self.state = State::Ready;
                self.status(reason, false, cx);
            }
            Event::PromptFailed(reason) => {
                self.state = State::Ready;
                self.status(reason, true, cx);
            }
            Event::Disconnected(reason) => {
                self.disconnect(cx);
                self.status(reason, true, cx);
            }
        }
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.requests = None;
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        self.state = State::Disconnected;
        self.status("Not connected", false, cx);
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.state == State::Working {
            if self.requests.as_ref().is_some_and(|tx| tx.try_send(Request::Cancel).is_ok()) {
                self.state = State::Cancelling;
                self.status("Cancelling…", false, cx);
            } else {
                self.disconnect(cx);
            }
        }
    }

    fn attach_selection(&mut self, cx: &mut Context<Self>) {
        let Some(sql) = self.workspace.upgrade().and_then(|ws| ws.read(cx).assistant_sql_selection(cx))
        else {
            return self.status("Select some SQL in the console before opening AI Assistant.", true, cx);
        };
        if sql.len() > MAX_PROMPT / 2 {
            return self.status("That SQL selection is too large. Select a smaller excerpt.", true, cx);
        }
        self.selection = Some(sql);
        self.status("Selection attached locally. Review it before sending.", false, cx);
    }

    fn send_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return;
        }
        let value = self.prompt.read(cx).value();
        let question = value.trim();
        if question.is_empty() {
            return;
        }
        let body = match &self.selection {
            Some(sql) => format!("{question}\n\nSQL explicitly selected by the user:\n{sql}"),
            None => question.to_owned(),
        };
        if body.len() > MAX_PROMPT {
            return self.status(
                "Prompt is too large. Shorten the question or remove the selection.",
                true,
                cx,
            );
        }
        if !self.requests.as_ref().is_some_and(|tx| tx.try_send(Request::Prompt(body)).is_ok()) {
            self.disconnect(cx);
            return self.status("The agent disconnected. Your prompt was not sent.", true, cx);
        }
        self.previous_prompt = question.to_owned();
        self.selection = None;
        self.prompt.update(cx, |input, cx| input.set_value("", window, cx));
        self.reply.clear();
        self.state = State::Working;
        self.status("Waiting for the agent…", false, cx);
    }
}

impl Render for AssistantView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let disconnected = self.state == State::Disconnected;
        let ready = self.state == State::Ready;
        let working = self.state == State::Working;
        let detail =
            |text: &'static str| div().text_size(px(12.)).text_color(theme.muted_foreground).child(text);
        v_flex()
            .gap_3()
            .child(detail("Only launch an ACP agent you trust. It runs with your user permissions, not in a sandbox."))
            .when(disconnected, |d| {
                d.child(
                    v_flex().gap_2()
                        .child(Input::new(&self.executable))
                        .child(Input::new(&self.args))
                        .child(
                            Button::new("acp-connect").label("Start agent").primary()
                                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
                        )
                )
            })
            .child(
                div().text_size(px(12.)).font_weight(FontWeight::MEDIUM)
                    .text_color(if self.is_error { theme.danger } else { theme.foreground })
                    .child(self.status.clone())
            )
            .when(!disconnected, |d| d.child(
                h_flex().gap_2()
                    .child(Button::new("acp-disconnect").label("Disconnect").small()
                        .on_click(cx.listener(|this, _, _, cx| this.disconnect(cx))))
                    .when(working, |d| d.child(Button::new("acp-cancel").label("Cancel reply").small()
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))))
            ))
            .when(!self.previous_prompt.is_empty(), |d| d.child(
                div().text_size(px(12.)).truncate().child(format!("You: {}", self.previous_prompt))
            ))
            .when(!self.reply.is_empty(), |d| {
                let reply = self.reply.clone();
                d.child(
                    div().id("acp-reply").max_h(px(240.)).overflow_y_scroll()
                        .rounded(px(6.)).border_1().border_color(theme.border).p_2()
                        .child(reply.clone())
                ).child(
                    Button::new("acp-copy").label("Copy response").small()
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(reply.clone())))
                )
            })
            .when(!disconnected, |d| {
                d.child(detail("Only your prompt and any attached SQL go to the agent. Review and redact them first. Nothing it suggests is run."))
                .when_some(self.selection.clone(), |d, sql| d.child(
                    v_flex().gap_1()
                        .child(detail("SQL attached to the next prompt:"))
                        .child(div().id("acp-selection").max_h(px(85.)).overflow_y_scroll()
                            .border_1().border_color(theme.border).p_2().child(sql))
                        .child(Button::new("acp-remove").label("Remove SQL").small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selection = None;
                                this.status("SQL selection removed.", false, cx);
                            })))
                ))
                .child(Input::new(&self.prompt))
                .child(
                    h_flex().gap_2()
                        .child(Button::new("acp-selection-add").label("Attach selected SQL").disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.attach_selection(cx))))
                        .child(Button::new("acp-send").label("Send").primary().disabled(!ready)
                            .on_click(cx.listener(|this, _, window, cx| this.send_prompt(window, cx))))
                )
            })
    }
}
