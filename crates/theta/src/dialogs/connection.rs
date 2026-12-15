//! The connection dialog (new / edit): kind selector, per-kind fields, SSH
//! tunnel, options, URL paste, inline test and validation.

use super::sqlite_drop::{self, SqliteDrop};
use super::ssh_edit::SshChoice;
use crate::connections::url::parse_connection_url;
use crate::connections::{ConnectionStore, TestOutcome, new_connection_id, test_connection};
use crate::explorer::db_icon;
use crate::workspace::Workspace;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Icon, IndexPath, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, ExternalPaths, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, div, px,
};
use std::path::PathBuf;
use theta_core::Family;
use theta_core::txn::{SqliteBegin, TransactionConfig, isolation_levels};
use theta_core::{ConnectionConfig, DatabaseKind, SslMode};
use theta_ui::DbKindIcon;

const COLORS: [(&str, &str); 5] = [
    ("Red", "#e5534b"),
    ("Orange", "#e0823d"),
    ("Green", "#57ab5a"),
    ("Blue", "#539bf5"),
    ("Purple", "#986ee2"),
];

const SSL_MODES: [SslMode; 4] = [SslMode::Disable, SslMode::Prefer, SslMode::Require, SslMode::VerifyFull];

/// The TLS dropdown's rows for a kind: the modes it implements, with the product's own wording
/// (`KindInfo::ssl_labels`).
fn ssl_choices(kind: DatabaseKind) -> Vec<(SslMode, &'static str)> {
    SSL_MODES.iter().zip(kind.info().ssl_labels).filter_map(|(m, l)| l.map(|l| (*m, l))).collect()
}

fn ssl_labels(kind: DatabaseKind) -> Vec<&'static str> {
    ssl_choices(kind).into_iter().map(|(_, l)| l).collect()
}

fn ssl_index(kind: DatabaseKind, mode: SslMode) -> usize {
    let choices = ssl_choices(kind);
    // A mode the kind does not offer (a config edited by hand, or switched from another kind) falls
    // back to the kind's default rather than to an arbitrary row.
    choices
        .iter()
        .position(|(m, _)| *m == mode)
        .or_else(|| choices.iter().position(|(m, _)| *m == kind.default_ssl_mode()))
        .unwrap_or(0)
}

/// What the TLS dropdown is called: SQL Server says "Encryption", ClickHouse picks a protocol.
fn ssl_title(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::SqlServer => "Encryption",
        DatabaseKind::ClickHouse => "Protocol",
        _ => "SSL mode",
    }
}
/// What the URL field suggests for `kind`: its own scheme and default port, not PostgreSQL's.
fn url_placeholder(kind: DatabaseKind) -> String {
    let info = kind.info();
    let scheme = info.url_schemes.first().copied().unwrap_or("postgres");
    if info.sections.file {
        return format!("Paste a connection URL, e.g. {scheme}:///path/to/database");
    }
    let port = info.default_port.map(|p| format!(":{p}")).unwrap_or_default();
    format!("Paste a connection URL, e.g. {scheme}://user:password@host{port}/database")
}

/// The file field's placeholder, marked as an example like the other fields' hints.
fn path_hint(kind: DatabaseKind) -> String {
    let p = kind.info().path_placeholder;
    if p.is_empty() { String::new() } else { format!("e.g. {p}") }
}

/// The picker's rows: "None", then every saved SSH configuration.
fn ssh_choices(profiles: &[crate::connections::ssh::SshProfile]) -> Vec<SshChoice> {
    std::iter::once(SshChoice::none("None")).chain(profiles.iter().map(SshChoice::of)).collect()
}

fn ssh_signature(choices: &[SshChoice]) -> Vec<(Option<String>, String, String)> {
    choices.iter().map(|c| (c.id.clone(), c.name.clone(), c.address.clone())).collect()
}

pub fn open(
    store: Entity<ConnectionStore>,
    edit: Option<String>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_form(store, edit, None, workspace, window, cx);
}

pub(crate) fn open_sqlite_drop(
    store: Entity<ConnectionStore>,
    file: SqliteDrop,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_form(store, None, Some(file), workspace, window, cx);
}

fn open_form(
    store: Entity<ConnectionStore>,
    edit: Option<String>,
    file: Option<SqliteDrop>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let focus_name = edit.is_some() || file.is_some();
    let title = if edit.is_some() {
        "Edit Connection"
    } else if file.is_some() {
        "Open SQLite Database"
    } else {
        "New Connection"
    };
    let form = cx.new(|cx| ConnectionForm::new(store, edit, file, workspace, window, cx));
    let (shown, focus) = (form.clone(), form.clone());
    // Dialogs sit on the popover colour, not the window background: the editor behind them is the darkest
    // surface, and the dialog would otherwise merge into it.
    window.open_dialog(cx, move |dialog, _, cx| {
        let on_ok = shown.clone();
        // Enter does the same wherever the focus is: save and connect, or say what is missing. Left to
        // the dialog it closed the form without a word.
        dialog.bg(cx.theme().popover).title(title).w(px(600.)).child(shown.clone()).on_ok(
            move |_, window, cx| {
                on_ok.update(cx, |f, cx| f.save(true, window, cx));
                false
            },
        )
    });
    // The first field that is typed into: the URL for a new connection (pasting one fills the form), the
    // name when editing or after dropping a database. The dialog initially moves focus to itself.
    window.defer(cx, move |window, cx| {
        let field = focus.read(cx).initial_field(focus_name);
        field.update(cx, |s, cx| s.focus(window, cx));
    });
}

enum TestState {
    Idle,
    Testing,
    Ok(TestOutcome),
    Failed(String, Option<String>),
}

/// One row of the database-type dropdown, drawn from the kind's descriptor.
#[derive(Clone)]
pub struct KindItem(pub DatabaseKind);

impl gpui_kit::component::select::SelectItem for KindItem {
    type Value = DatabaseKind;

    fn title(&self) -> SharedString {
        self.0.info().label.into()
    }

    fn display_title(&self) -> Option<gpui_kit::AnyElement> {
        Some(self.row(false))
    }

    fn render(&self, _: &mut Window, _: &mut gpui_kit::App) -> impl IntoElement {
        self.row(true)
    }

    fn value(&self) -> &DatabaseKind {
        &self.0
    }

    /// Type-to-filter finds a kind by its label, its URL schemes and its keywords.
    fn matches(&self, query: &str) -> bool {
        kind_matches(self.0, query)
    }
}

/// Does `query` select `kind` in the dropdown?
///
/// A word of the label, a URL scheme or a keyword must start with the query; only from three
/// characters on is a match inside a word enough. A plain substring match made "sq" list
/// PostgreSQL and MySQL next to SQLite, which is not what someone typing the start of a name
/// means, while "sql" should still find all three.
fn kind_matches(kind: DatabaseKind, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let i = kind.info();
    let label = i.label.to_lowercase();
    let fields = std::iter::once(label.as_str())
        .chain(i.url_schemes.iter().copied())
        .chain(i.keywords.iter().copied());
    fields.into_iter().any(|f| {
        let word_start =
            f.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).any(|w| w.starts_with(&q));
        word_start || (q.chars().count() >= 3 && f.contains(&q))
    })
}

impl KindItem {
    fn row(&self, _in_list: bool) -> gpui_kit::AnyElement {
        h_flex()
            .gap_2()
            .items_center()
            .child(DbKindIcon::new(db_icon(self.0)).size(px(15.)))
            .child(div().text_size(px(13.)).child(SharedString::from(self.0.info().label)))
            .into_any_element()
    }
}

pub struct ConnectionForm {
    store: Entity<ConnectionStore>,
    workspace: WeakEntity<Workspace>,
    config_id: String,
    kind: DatabaseKind,
    kind_select: Entity<SelectState<SearchableVec<KindItem>>>,
    url: Entity<InputState>,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    path: Entity<InputState>,
    ssl: Entity<SelectState<Vec<&'static str>>>,
    /// The saved SSH configurations, with "None" first: the value is the id of the one the connection
    /// tunnels through, or `None` for a direct connection.
    ssh: Entity<SelectState<SearchableVec<SshChoice>>>,
    /// What the picker lists now, to tell a change in the saved configurations from the store's many
    /// other notifications (a connection finishing, a catalog loading), which must not reset the test.
    ssh_rows: Vec<(Option<String>, String, String)>,
    /// The id of the SSH configuration in use, `None` for a direct connection.
    ssh_id: Option<String>,
    create_if_missing: bool,
    sqlite_drop_epoch: u64,
    read_only: bool,
    /// Manual transactions by default for this connection (the title bar can still change it per session).
    manual_txn: bool,
    isolation: Entity<SelectState<Vec<&'static str>>>,
    color: Option<&'static str>,
    errors: Vec<(&'static str, String)>,
    test: TestState,
    keychain_ok: Option<bool>,
    test_epoch: u64,
    /// The name this form filled in from a URL. While Name still holds it, a longer URL replaces it, so
    /// typing `postgres://…` one character at a time ends with the final name, not `p`; once the user
    /// writes their own name it stays.
    auto_name: String,
    /// The last input event was a mouse press, so a focus change should place the caret rather
    /// than select the field (Tab selects, like every native form).
    pointer_focus: bool,
    _subscriptions: Vec<Subscription>,
}

/// The choices of the isolation select: isolation levels, or SQLite's BEGIN modes.
fn level_labels(kind: DatabaseKind) -> Vec<&'static str> {
    match kind.family() {
        Family::Sqlite => SqliteBegin::ALL.iter().map(|m| m.label()).collect(),
        _ => isolation_levels(kind).iter().map(|l| l.label()).collect(),
    }
}

fn level_index(kind: DatabaseKind, t: &TransactionConfig) -> usize {
    match kind.family() {
        Family::Sqlite => SqliteBegin::ALL.iter().position(|m| *m == t.sqlite_begin).unwrap_or(0),
        _ => isolation_levels(kind).iter().position(|l| *l == t.isolation).unwrap_or(0),
    }
}

fn input(
    window: &mut Window,
    cx: &mut Context<ConnectionForm>,
    placeholder: &str,
    value: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.to_string();
    let value = value.to_string();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
}

fn secret_input(
    window: &mut Window,
    cx: &mut Context<ConnectionForm>,
    placeholder: &str,
    value: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.to_string();
    let value = value.to_string();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value).masked(true))
}

impl ConnectionForm {
    fn new(
        store: Entity<ConnectionStore>,
        edit: Option<String>,
        file: Option<SqliteDrop>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let existing = edit.as_ref().and_then(|id| store.read(cx).config_with_secrets(id));
        let from_drop = file.is_some();
        let c = existing.unwrap_or_else(|| match file {
            Some(file) => {
                let mut c = ConnectionConfig::new(new_connection_id(), file.name, DatabaseKind::Sqlite);
                c.path = file.path;
                c
            }
            None => ConnectionConfig::new(new_connection_id(), "", DatabaseKind::Postgres),
        });
        let info = c.kind.info();
        let port = if c.port == 0 { String::new() } else { c.port.to_string() };
        let ssl_ix = ssl_index(c.kind, c.ssl_mode);

        let url = input(window, cx, &url_placeholder(c.kind), "");
        let name = input(window, cx, "Production (read-only)", &c.name);
        let host = input(window, cx, info.host_placeholder, &c.host);
        let port = input(window, cx, &info.default_port.map(|p| p.to_string()).unwrap_or_default(), &port);
        // "e.g." keeps an example from passing for a value that is filled in.
        let user = input(window, cx, &format!("e.g. {}", info.user_placeholder), &c.user);
        let password = secret_input(window, cx, "Password", c.password.as_deref().unwrap_or(""));
        let database = input(window, cx, info.database_placeholder, &c.database);
        let path = input(window, cx, &path_hint(c.kind), &c.path);
        let ssh_choices = ssh_choices(store.read(cx).ssh_profiles());
        // A reference to a configuration that is gone reads as "None".
        let ssh_ix = c
            .ssh_profile
            .as_ref()
            .and_then(|id| ssh_choices.iter().position(|ch| ch.id.as_ref() == Some(id)))
            .unwrap_or(0);
        let ssh_rows = ssh_signature(&ssh_choices);
        let ssh_id = ssh_choices[ssh_ix].id.clone();
        let ssh = cx.new(|cx| {
            SelectState::new(SearchableVec::new(ssh_choices), Some(IndexPath::new(ssh_ix)), window, cx)
                .searchable(true)
        });
        let kind_ix = DatabaseKind::ALL.iter().position(|k| *k == c.kind).unwrap_or(0);
        let kind_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(DatabaseKind::ALL.iter().map(|k| KindItem(*k)).collect::<Vec<_>>()),
                Some(IndexPath::new(kind_ix)),
                window,
                cx,
            )
            .searchable(true)
        });
        let ssl = cx.new(|cx| SelectState::new(ssl_labels(c.kind), Some(IndexPath::new(ssl_ix)), window, cx));
        let isolation = cx.new(|cx| {
            SelectState::new(
                level_labels(c.kind),
                Some(IndexPath::new(level_index(c.kind, &c.transaction))),
                window,
                cx,
            )
        });

        let mut subscriptions = Vec::new();
        // Pasting a URL fills the form as soon as it parses.
        subscriptions.push(cx.subscribe_in(&url, window, |this, state, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.forget_test(cx);
            }
            if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                let text = state.read(cx).value().to_string();
                if text.contains("://") || text.starts_with("sqlite:") || text.starts_with("duckdb:") {
                    this.apply_url(&text, window, cx);
                }
            }
        }));
        // Enter in any field triggers the primary action.
        for input in [
            &name,
            &host,
            &port,
            &user,
            &password,
            &database,
            &path,
        ] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, state, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.save(true, window, cx),
                        // A test result describes the settings it was run with.
                        InputEvent::Change => this.forget_test(cx),
                        // Tabbing into a field selects its text so typing replaces a default.
                        InputEvent::Focus if !this.pointer_focus => {
                            state.update(cx, |s, cx| s.select_all(window, cx))
                        }
                        _ => {}
                    }
                },
            ));
        }
        subscriptions.push(cx.subscribe_in(
            &kind_select,
            window,
            |this, _, ev: &gpui_kit::component::select::SelectEvent<SearchableVec<KindItem>>, window, cx| {
                if let gpui_kit::component::select::SelectEvent::Confirm(Some(item)) = ev {
                    this.set_kind(*item, window, cx);
                }
            },
        ));
        // ClickHouse's HTTPS port differs from its HTTP one: follow the protocol while the port is a default.
        subscriptions.push(cx.subscribe_in(
            &ssl,
            window,
            |this, _, ev: &gpui_kit::component::select::SelectEvent<Vec<&'static str>>, window, cx| {
                let gpui_kit::component::select::SelectEvent::Confirm(Some(_)) = ev else { return };
                let Some(tls) = this.kind.info().tls_port else { return };
                let plain = this.kind.default_port().map(|p| p.to_string()).unwrap_or_default();
                let current = this.text(&this.port, cx);
                let secure = this
                    .ssl
                    .read(cx)
                    .selected_index(cx)
                    .and_then(|ix| ssl_choices(this.kind).get(ix.row).map(|(m, _)| *m))
                    .is_some_and(|m| m != SslMode::Disable);
                if current.is_empty() || current == plain || current == tls.to_string() {
                    Self::set_text(&this.port, &if secure { tls.to_string() } else { plain }, window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &ssh,
            window,
            |this, _, ev: &gpui_kit::component::select::SelectEvent<SearchableVec<SshChoice>>, _, cx| {
                if let gpui_kit::component::select::SelectEvent::Confirm(Some(value)) = ev {
                    this.ssh_id = value.clone();
                }
                this.forget_test(cx);
                cx.notify();
            },
        ));
        // A configuration saved or deleted in the manager on top of this dialog shows up in the picker.
        subscriptions.push(cx.observe_in(&store, window, |this, _, window, cx| this.refresh_ssh(None, window, cx)));

        // Probing the keychain can block on D-Bus, so do it off the UI thread.
        let secrets = store.read(cx).secrets();
        cx.spawn(async move |this, cx| {
            let ok = cx.background_spawn(async move { secrets.persistent() }).await;
            this.update(cx, |this, cx| {
                this.keychain_ok = Some(ok);
                cx.notify();
            })
            .ok();
        })
        .detach();

        Self {
            store,
            workspace,
            config_id: c.id.clone(),
            kind: c.kind,
            kind_select,
            url,
            name,
            host,
            port,
            user,
            password,
            database,
            path,
            ssl,
            ssh,
            ssh_rows,
            ssh_id,
            create_if_missing: false,
            sqlite_drop_epoch: 0,
            read_only: c.read_only,
            manual_txn: c.transaction.manual,
            isolation,
            color: COLORS.iter().find(|(_, hex)| Some(*hex) == c.color.as_deref()).map(|(_, h)| *h),
            errors: Vec::new(),
            test: TestState::Idle,
            pointer_focus: false,
            keychain_ok: None,
            test_epoch: 0,
            auto_name: if from_drop { c.name } else { String::new() },
            _subscriptions: subscriptions,
        }
    }

    fn initial_field(&self, focus_name: bool) -> Entity<InputState> {
        if focus_name { self.name.clone() } else { self.url.clone() }
    }

    /// Put the cursor in the first field that failed validation.
    fn focus_first_error(&self, window: &mut Window, cx: &mut Context<Self>) {
        let field = |name: &str| match name {
            "url" => Some(&self.url),
            "name" => Some(&self.name),
            "host" => Some(&self.host),
            "port" => Some(&self.port),
            "user" => Some(&self.user),
            "path" => Some(&self.path),
            _ => None,
        };
        if let Some(input) = self.errors.iter().find_map(|(f, _)| field(f)) {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    fn text(&self, state: &Entity<InputState>, cx: &gpui_kit::App) -> String {
        state.read(cx).value().trim().to_string()
    }

    fn set_text(state: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = value.to_string();
        state.update(cx, |s, cx| s.set_value(value, window, cx));
    }

    fn apply_url(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        match parse_connection_url(text) {
            Ok(p) => {
                self.set_kind(p.kind, window, cx);
                Self::set_text(&self.host, &p.host, window, cx);
                Self::set_text(
                    &self.port,
                    &if p.port == 0 { String::new() } else { p.port.to_string() },
                    window,
                    cx,
                );
                Self::set_text(&self.user, &p.user, window, cx);
                Self::set_text(&self.password, p.password.as_deref().unwrap_or(""), window, cx);
                Self::set_text(&self.database, &p.database, window, cx);
                Self::set_text(&self.path, &p.path, window, cx);
                let current = self.text(&self.name, cx);
                if current.is_empty() || current == self.auto_name {
                    let suggested = p.suggested_name();
                    Self::set_text(&self.name, &suggested, window, cx);
                    self.auto_name = suggested;
                }
                if let Some(ssl) = p.ssl_mode {
                    let ix = ssl_index(p.kind, ssl);
                    self.ssl.update(cx, |s, cx| s.set_selected_index(Some(IndexPath::new(ix)), window, cx));
                }
                self.errors.retain(|(f, _)| *f != "url");
            }
            Err(e) => {
                self.errors.retain(|(f, _)| *f != "url");
                self.errors.push(("url", e));
            }
        }
        cx.notify();
    }

    fn set_kind(&mut self, kind: DatabaseKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        // Only replace a port the user has not customised.
        let current_port = self.text(&self.port, cx);
        let default_of_old = self.kind.default_port().map(|p| p.to_string()).unwrap_or_default();
        if current_port.is_empty() || current_port == default_of_old {
            Self::set_text(
                &self.port,
                &kind.default_port().map(|p| p.to_string()).unwrap_or_default(),
                window,
                cx,
            );
        }
        self.kind = kind;
        self.sqlite_drop_epoch += 1;
        // The hints are the new product's: a SQL Server user is `sa`, not `postgres`.
        let info = kind.info();
        for (state, hint) in [
            (&self.url, url_placeholder(kind)),
            (&self.host, info.host_placeholder.to_string()),
            (&self.user, format!("e.g. {}", info.user_placeholder)),
            (&self.database, info.database_placeholder.to_string()),
            (&self.path, path_hint(kind)),
        ] {
            state.update(cx, |s, cx| s.set_placeholder(hint, window, cx));
        }
        let ix = ssl_index(kind, kind.default_ssl_mode());
        self.ssl.update(cx, |s, cx| {
            s.set_items(ssl_labels(kind), window, cx);
            s.set_selected_index(Some(IndexPath::new(ix)), window, cx);
        });
        self.isolation.update(cx, |s, cx| {
            s.set_items(level_labels(kind), window, cx);
            s.set_selected_index(Some(IndexPath::new(0)), window, cx);
        });
        // By value, not row: with a filter typed the rows of the dropdown are not `ALL`'s.
        self.kind_select.update(cx, |s, cx| s.set_selected_value(&kind, window, cx));
        self.errors.clear();
        self.forget_test(cx);
        cx.notify();
    }

    fn browse(&mut self, target: BrowseTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.sqlite_drop_epoch += 1;
        let epoch = self.sqlite_drop_epoch;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update_in(cx, |this, window, cx| {
                if this.sqlite_drop_epoch != epoch {
                    return;
                }
                let state = match target {
                    BrowseTarget::Database => &this.path,
                };
                Self::set_text(state, &path.to_string_lossy(), window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn drop_sqlite(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        self.sqlite_drop_epoch += 1;
        let epoch = self.sqlite_drop_epoch;
        let path = match sqlite_drop::single_path(paths.paths()) {
            Ok(path) => path,
            Err(error) => {
                self.sqlite_drop_error(error, cx);
                return;
            }
        };
        let before = state_raw(&self.path, cx);
        let task = cx.background_spawn(async move { sqlite_drop::validate(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |form, window, cx| {
                // A newer drop, a Browse action or a typed replacement wins.
                if form.sqlite_drop_epoch != epoch || state_raw(&form.path, cx) != before {
                    return;
                }
                match result {
                    Ok(file) => {
                        let name = form.text(&form.name, cx);
                        if name.is_empty() || name == form.auto_name {
                            Self::set_text(&form.name, &file.name, window, cx);
                            form.auto_name = file.name;
                        }
                        Self::set_text(&form.path, &file.path, window, cx);
                        form.create_if_missing = false;
                        form.errors.retain(|(field, _)| *field != "path");
                        form.forget_test(cx);
                        cx.notify();
                    }
                    Err(error) => form.sqlite_drop_error(error, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    fn sqlite_drop_error(&mut self, error: &'static str, cx: &mut Context<Self>) {
        self.errors.retain(|(field, _)| *field != "path");
        self.errors.push(("path", error.into()));
        cx.notify();
    }

    /// Validate and build the config. Errors are recorded per field.
    fn build(&mut self, cx: &gpui_kit::App) -> Option<ConnectionConfig> {
        self.errors.clear();
        let mut errors: Vec<(&'static str, String)> = Vec::new();
        let name = self.text(&self.name, cx);
        if name.is_empty() {
            errors.push(("name", "Give the connection a name.".into()));
        }
        let mut config = ConnectionConfig::new(self.config_id.clone(), name, self.kind);
        config.read_only = self.read_only;
        config.transaction = {
            let ix = self.isolation.read(cx).selected_index(cx).map_or(0, |i| i.row);
            let mut t = TransactionConfig { manual: self.manual_txn, ..Default::default() };
            match self.kind.family() {
                Family::Sqlite => t.sqlite_begin = SqliteBegin::ALL.get(ix).copied().unwrap_or_default(),
                _ => t.isolation = isolation_levels(self.kind).get(ix).copied().unwrap_or_default(),
            }
            t
        };
        config.color = self.color.map(str::to_string);
        let sections = self.kind.info().sections;
        if sections.file {
            // File names can end in whitespace. Use the actual path, not a different nearby file.
            config.path = state_raw(&self.path, cx);
            config.host.clear();
            config.port = 0;
            if config.path.trim().is_empty() {
                errors.push(("path", "Choose a database file.".into()));
            } else if !(sections.create_file && self.create_if_missing)
                && config.path != ":memory:"
                && !std::path::Path::new(&config.path).exists()
            {
                errors.push((
                    "path",
                    "This file does not exist. Turn on “Create if missing” to create it.".into(),
                ));
            }
        }
        if sections.network {
            config.host = self.text(&self.host, cx);
            if config.host.is_empty() {
                errors.push(("host", "Enter a host name.".into()));
            }
            let port = self.text(&self.port, cx);
            match port.parse::<u16>() {
                Ok(p) if p > 0 => config.port = p,
                _ if port.is_empty() => config.port = self.kind.default_port().unwrap_or(0),
                _ => errors.push(("port", "Port must be a number between 1 and 65535.".into())),
            }
            config.user = self.text(&self.user, cx);
            if config.user.is_empty() {
                errors.push(("user", "Enter a user name.".into()));
            }
            let password = state_raw(&self.password, cx);
            config.password = (!password.is_empty()).then_some(password);
            config.database = self.text(&self.database, cx);
            if sections.ssl {
                config.ssl_mode = self
                    .ssl
                    .read(cx)
                    .selected_index(cx)
                    .and_then(|ix| ssl_choices(self.kind).get(ix.row).map(|(m, _)| *m))
                    .unwrap_or_else(|| self.kind.default_ssl_mode());
            }
        }
        if sections.ssh {
            config.ssh_profile = self.selected_ssh(cx);
        }
        if errors.is_empty() {
            Some(config)
        } else {
            self.errors = errors;
            None
        }
    }

    /// The id of the SSH configuration picked in the dropdown, `None` for a direct connection.
    /// Kept in the form rather than read back from the dropdown, whose selection lags a `set_items`.
    fn selected_ssh(&self, _cx: &gpui_kit::App) -> Option<String> {
        self.ssh_id.clone()
    }

    /// Rebuild the picker's rows from the store, keeping the choice (or selecting `pick`). A choice that
    /// no longer exists falls back to "None".
    fn refresh_ssh(&mut self, pick: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let explicit = pick.is_some();
        let keep = pick.or_else(|| self.selected_ssh(cx));
        let choices = ssh_choices(self.store.read(cx).ssh_profiles());
        let signature = ssh_signature(&choices);
        // Nothing to redraw when only the store's unrelated state changed.
        if signature == self.ssh_rows && !explicit {
            return;
        }
        self.ssh_rows = signature;
        let ix = keep.and_then(|id| choices.iter().position(|c| c.id.as_ref() == Some(&id))).unwrap_or(0);
        self.ssh_id = choices[ix].id.clone();
        self.ssh.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(choices), window, cx);
            s.set_selected_index(Some(IndexPath::new(ix)), window, cx);
        });
        self.forget_test(cx);
        cx.notify();
    }

    /// New…: create a configuration and use it for this connection.
    fn new_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        let done: super::ssh_edit::Saved = std::rc::Rc::new(move |id, window, cx| {
            view.update(cx, |this, cx| this.refresh_ssh(Some(id), window, cx));
        });
        super::ssh_edit::open(self.store.clone(), None, None, Some(done), window, cx);
    }

    /// Edit…: the selected configuration; the note in the editor counts the connections other than this one.
    fn edit_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_ssh(cx) else { return };
        let this_connection = self.config_id.clone();
        super::ssh_edit::open(self.store.clone(), Some(id), Some(this_connection), None, window, cx);
    }

    /// The switch: off means "None"; on picks the first configuration, or starts a new one when there is none.
    fn set_ssh_on(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !on {
            self.ssh_id = None;
            self.ssh.update(cx, |s, cx| s.set_selected_index(Some(IndexPath::new(0)), window, cx));
            self.forget_test(cx);
            cx.notify();
        } else if self.store.read(cx).ssh_profiles().is_empty() {
            self.new_ssh(window, cx);
        } else {
            self.ssh_id = self.store.read(cx).ssh_profiles().first().map(|p| p.id.clone());
            self.ssh.update(cx, |s, cx| s.set_selected_index(Some(IndexPath::new(1)), window, cx));
            self.forget_test(cx);
            cx.notify();
        }
    }

    fn create_file_if_needed(&self, config: &ConnectionConfig) -> Result<(), String> {
        if config.kind.is_file_based()
            && self.create_if_missing
            && config.path != ":memory:"
            && !std::path::Path::new(&config.path).exists()
        {
            let path = PathBuf::from(&config.path);
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).map_err(|e| {
                    format!(
                        "The folder {} could not be created. {}",
                        dir.display(),
                        theta_core::friendly::plain(&e.to_string())
                    )
                })?;
            }
            // Another app might have created it since the check; don't truncate its file.
            if let Err(e) = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(theta_core::friendly::io_message(&e, &path, theta_core::friendly::IoOp::Write));
            }
        }
        Ok(())
    }

    fn save(&mut self, connect: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.build(cx) else {
            self.focus_first_error(window, cx);
            cx.notify();
            return;
        };
        if let Err(e) = self.create_file_if_needed(&config) {
            self.errors.push(("path", e));
            cx.notify();
            return;
        }
        let id = config.id.clone();
        let exists = self.store.read(cx).config(&id).is_some();
        self.store.update(cx, |s, cx| {
            if exists {
                s.update(config, cx);
            } else {
                s.add(config, cx);
            }
        });
        window.close_dialog(cx);
        if connect {
            self.workspace.update(cx, |ws, cx| ws.use_connection(&id, cx)).ok();
        }
    }

    /// Drop the banner (and ignore a test still running) when the settings it speaks about change.
    fn forget_test(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.test, TestState::Idle) {
            self.test_epoch += 1;
            self.test = TestState::Idle;
            cx.notify();
        }
    }

    fn run_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.build(cx) else {
            self.focus_first_error(window, cx);
            cx.notify();
            return;
        };
        if self.kind.is_file_based() && self.create_if_missing && !std::path::Path::new(&config.path).exists()
        {
            self.test = TestState::Failed("The file will be created when you save the connection.".into(), None);
            cx.notify();
            return;
        }
        self.test_epoch += 1;
        let epoch = self.test_epoch;
        self.test = TestState::Testing;
        cx.notify();
        let _ = window;
        // The saved SSH configuration becomes the tunnel the driver takes, here as when connecting.
        let config = match self.store.read(cx).resolver().attach_ssh(config) {
            Ok(c) => c,
            Err(e) => {
                self.test = TestState::Failed(e.to_string(), None);
                cx.notify();
                return;
            }
        };
        let shown_config = config.clone();
        cx.spawn(async move |this, cx| {
            let result = test_connection(config).await;
            this.update(cx, |this, cx| {
                if this.test_epoch != epoch {
                    return;
                }
                this.test = match result {
                    Ok(outcome) => TestState::Ok(outcome),
                    Err(e) => TestState::Failed(
                        crate::connections::connect_failure_reason(&e, Some(&shown_config)),
                        crate::connections::connect_failure_details(&e, Some(&shown_config)),
                    ),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn error_for(&self, field: &str) -> Option<&String> {
        self.errors.iter().find(|(f, _)| *f == field).map(|(_, m)| m)
    }
}

fn state_raw(state: &Entity<InputState>, cx: &gpui_kit::App) -> String {
    state.read(cx).value().to_string()
}

#[derive(Clone, Copy)]
enum BrowseTarget {
    Database,
}

pub(super) fn field(
    label: &'static str,
    control: impl IntoElement,
    error: Option<&String>,
    cx: &gpui_kit::App,
) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(control)
        .when_some(error.cloned(), |d, e| d.child(div().text_size(px(12.)).text_color(theme.danger).child(e)))
}

impl Render for ConnectionForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sections = self.kind.info().sections;
        // Header, the result slot and the footer stay; the fields scroll in what is left of the window.
        let max_h = (f32::from(window.viewport_size().height) - 276.0).max(200.0);

        let test_row = match &self.test {
            TestState::Idle => None,
            TestState::Testing => Some(
                h_flex()
                    .gap_2()
                    .items_center()
                    .p_2()
                    .child(Spinner::new().xsmall())
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child("Testing connection…"),
                    )
                    .into_any_element(),
            ),
            TestState::Ok(o) => Some(
                h_flex()
                    .gap_2()
                    .items_center()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.success.opacity(0.5))
                    .bg(theme.success.opacity(0.1))
                    .child(Icon::new(IconName::CircleCheck).size(px(14.)).text_color(theme.success))
                    .child(div().text_size(px(12.)).child(format!(
                        "Connection successful · {} · {}",
                        o.server_version,
                        theta_core::text::duration(o.latency)
                    )))
                    .into_any_element(),
            ),
            TestState::Failed(e, details) => Some(
                h_flex()
                    .gap_2()
                    .items_start()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.danger.opacity(0.5))
                    .bg(theme.danger.opacity(0.1))
                    .child(Icon::new(IconName::CircleAlert).size(px(14.)).text_color(theme.danger).mt(px(1.)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_size(px(12.)).child(e.clone()))
                            .when_some(details.clone(), |d, t| {
                                d.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(theme.muted_foreground)
                                        .child(format!("Details: {t}")),
                                )
                            }),
                    )
                    .into_any_element(),
            ),
        };
        let testing = matches!(self.test, TestState::Testing);

        let body = v_flex()
            .gap_3()
            .pt_3()
            .px_1p5()
            .pb_1()
            .child(field(
                "Database type",
                Select::new(&self.kind_select).placeholder("Choose a database type"),
                None,
                cx,
            ))
            .child(field(
                "Connection URL",
                Input::new(&self.url)
                    .small()
                    .prefix(Icon::new(IconName::Link).size(px(13.)).text_color(theme.muted_foreground)),
                self.error_for("url"),
                cx,
            ))
            .child(field("Name", Input::new(&self.name), self.error_for("name"), cx))
            .when(sections.network, |d| {
                d.child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(field("Host", Input::new(&self.host), self.error_for("host"), cx))
                        .child(div().w(px(110.)).child(field(
                            "Port",
                            Input::new(&self.port),
                            self.error_for("port"),
                            cx,
                        ))),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(field("User", Input::new(&self.user), self.error_for("user"), cx))
                        .child(field("Password", Input::new(&self.password).mask_toggle(), None, cx)),
                )
                .when(self.keychain_ok == Some(false), |d| {
                    d.child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Icon::new(IconName::Info).size(px(12.)).text_color(theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted_foreground)
                                    .child("Password will not be saved (no system keychain)"),
                            ),
                    )
                })
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(field("Database", Input::new(&self.database), None, cx))
                        .children(
                            sections
                                .ssl
                                .then(|| field(ssl_title(self.kind), Select::new(&self.ssl), None, cx)),
                        ),
                )
            })
            .when(sections.file, |d| {
                let file_field =
                    field(
                        "Database file",
                        h_flex().gap_2().child(div().flex_1().child(Input::new(&self.path))).child(
                            Button::new("browse-db").label("Browse…").on_click(cx.listener(
                                |this, _, window, cx| this.browse(BrowseTarget::Database, window, cx),
                            )),
                        ),
                        self.error_for("path"),
                        cx,
                    );
                let file_field =
                    v_flex().gap_2().child(file_field).when(self.kind == DatabaseKind::Sqlite, |d| {
                        d.on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                            this.drop_sqlite(paths, window, cx);
                        }))
                        .child(
                            h_flex()
                                .id("sqlite-file-drop")
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .border_1()
                                .border_dashed()
                                .border_color(theme.border)
                                .px_3()
                                .py_2()
                                .text_size(px(12.))
                                .text_color(theme.muted_foreground)
                                .child(Icon::new(IconName::FileUp).size(px(14.)))
                                .child("Drop an existing SQLite file here")
                                .drag_over::<ExternalPaths>(|style, _, _, cx| {
                                    style.bg(cx.theme().accent).border_color(cx.theme().ring)
                                }),
                        )
                    });
                d.child(file_field).when(sections.create_file, |d| {
                    d.child(
                        Switch::new("create-missing")
                            .label("Create if missing")
                            .checked(self.create_if_missing)
                            .on_change(cx.listener(|this, v, _, cx| {
                                this.create_if_missing = *v;
                                cx.notify();
                            })),
                    )
                })
            })
            // SSH tunnel (kinds that connect over a network): one of the saved configurations
            .when(sections.ssh, |d| {
                let selected = self.selected_ssh(cx);
                let on = selected.is_some();
                let detail = selected.as_ref().and_then(|id| self.store.read(cx).ssh_profile(id).cloned());
                d.child(div().h(px(1.)).bg(theme.border))
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Icon::new(IconName::KeyRound)
                                            .size(px(14.))
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(div().font_weight(FontWeight::MEDIUM).child("Use SSH tunnel")),
                            )
                            .child(Switch::new("ssh-enabled").checked(on).on_change(cx.listener(
                                |this, v, window, cx| this.set_ssh_on(*v, window, cx),
                            ))),
                    )
                    .when(on, |d| {
                        d.child(field(
                            "SSH configuration",
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(Select::new(&self.ssh).placeholder("None")))
                                .child(Button::new("ssh-new").label("New…").on_click(
                                    cx.listener(|this, _, window, cx| this.new_ssh(window, cx)),
                                ))
                                .child(Button::new("ssh-edit").label("Edit…").on_click(
                                    cx.listener(|this, _, window, cx| this.edit_ssh(window, cx)),
                                ))
                                .child(Button::new("ssh-manage").label("Manage…").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        super::ssh_configs::open(this.store.clone(), window, cx)
                                    }),
                                )),
                            None,
                            cx,
                        ))
                        .when_some(detail, |d, p| {
                            d.child(
                                div().text_size(px(12.)).text_color(theme.muted_foreground).child(format!(
                                    "{} · {}",
                                    p.address(),
                                    p.auth_label()
                                )),
                            )
                        })
                    })
            })
            // Options
            .child(div().h(px(1.)).bg(theme.border))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(Switch::new("read-only").label("Read-only").checked(self.read_only).on_change(
                        cx.listener(|this, v, _, cx| {
                            this.read_only = *v;
                            cx.notify();
                        }),
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted_foreground)
                                    .mr_1()
                                    .child("Colour"),
                            )
                            .child(self.color_swatch(None, cx))
                            .children(COLORS.iter().map(|(_, hex)| self.color_swatch(Some(*hex), cx))),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    // ClickHouse over HTTP has no transactions to make manual.
                    .children(self.kind.unsupported(theta_core::Feature::Transactions).is_none().then(|| {
                        Switch::new("manual-txn")
                            .label("Manual transactions")
                            .checked(self.manual_txn)
                            .on_change(cx.listener(|this, v, _, cx| {
                                this.manual_txn = *v;
                                cx.notify();
                            }))
                    }))
                    // A product with no isolation levels to choose (DuckDB, ClickHouse) shows no dropdown.
                    .children((!level_labels(self.kind).is_empty()).then(|| {
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_size(px(12.)).text_color(theme.muted_foreground).child(
                                if self.kind.family() == Family::Sqlite { "BEGIN mode" } else { "Isolation" },
                            ))
                            .child(div().w(px(180.)).child(Select::new(&self.isolation)))
                    })),
            );
        // A fixed slot: the result of a test appears in it without moving the buttons below, and an
        // untouched form says what the button does instead of leaving a gap.
        let result_slot = div().min_h(px(56.)).flex().items_center().child(div().w_full().child(test_row.unwrap_or_else(|| {
            div()
                .px_2()
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child("Test Connection checks these settings without saving them.")
                .into_any_element()
        })));

        v_flex()
            .gap_3()
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.pointer_focus = true))
            .capture_key_down(cx.listener(|this, _, _, _| this.pointer_focus = false))
            .child(div().max_h(px(max_h)).overflow_y_scrollbar().child(body))
            .child(result_slot)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .mt_1()
                    .pt_3()
                    // The form above reserves a scrollbar gutter; keep the footer on the same grid.
                    .pr(px(7.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("test-connection")
                            .icon(Icon::new(IconName::Zap))
                            .label("Test Connection")
                            .loading(testing)
                            .on_click(cx.listener(|this, _, window, cx| this.run_test(window, cx))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("cancel")
                                    .label("Cancel")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("save").label("Save").on_click(
                                    cx.listener(|this, _, window, cx| this.save(false, window, cx)),
                                ),
                            )
                            .child(
                                Button::new("save-connect")
                                    .primary()
                                    .label("Save & Connect")
                                    .on_click(cx.listener(|this, _, window, cx| this.save(true, window, cx))),
                            ),
                    ),
            )
    }
}

impl ConnectionForm {
    fn color_swatch(&self, hex: Option<&'static str>, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = cx.theme().clone();
        let selected = self.color == hex;
        let id = SharedString::from(format!("color-{}", hex.unwrap_or("none")));
        let fill = hex.and_then(|h| u32::from_str_radix(&h[1..], 16).ok()).map(gpui_kit::rgb);
        div()
            .id(id)
            .size(px(18.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .border_2()
            .border_color(if selected { theme.ring } else { theme.transparent })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.color = hex;
                cx.notify();
            }))
            .child(match fill {
                Some(c) => div().size(px(12.)).rounded_full().bg(c).into_any_element(),
                None => div()
                    .size(px(12.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.muted_foreground)
                    .into_any_element(),
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::component::select::SelectDelegate as _;

    fn matching(q: &str) -> Vec<DatabaseKind> {
        DatabaseKind::ALL.iter().copied().filter(|k| kind_matches(*k, q)).collect()
    }

    #[test]
    fn short_queries_match_word_starts_only() {
        assert_eq!(matching(""), DatabaseKind::ALL.to_vec());
        assert_eq!(matching("sq"), vec![DatabaseKind::Sqlite, DatabaseKind::SqlServer]);
        assert_eq!(
            matching("po"),
            vec![DatabaseKind::Postgres, DatabaseKind::CockroachDb, DatabaseKind::TimescaleDb],
            "PostgreSQL, and the products whose keywords say postgres wire / postgis"
        );
        assert_eq!(matching("pg"), vec![DatabaseKind::Postgres], "keyword");
        assert_eq!(matching("maria"), vec![DatabaseKind::MySql], "keyword of a combined label");
        assert_eq!(matching("zz"), vec![]);
    }

    #[test]
    fn longer_queries_match_inside_words() {
        let sql = matching("sql");
        for k in [DatabaseKind::Postgres, DatabaseKind::MySql, DatabaseKind::Sqlite, DatabaseKind::SqlServer]
        {
            assert!(sql.contains(&k), "{k:?} contains it");
        }
        assert_eq!(matching("duck"), vec![DatabaseKind::DuckDb]);
        assert_eq!(matching("cockroach"), vec![DatabaseKind::CockroachDb]);
        assert_eq!(matching("sqli"), vec![DatabaseKind::Sqlite]);
        assert_eq!(matching("SQLITE"), vec![DatabaseKind::Sqlite], "case-insensitive");
    }

    /// The dropdown filtered nothing while its delegate was a plain `Vec` (whose
    /// `perform_search` does nothing); `SearchableVec` is what actually applies `matches`.
    #[gpui_kit::test]
    fn the_dropdown_delegate_filters(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let mut items =
                SearchableVec::new(DatabaseKind::ALL.iter().map(|k| KindItem(*k)).collect::<Vec<_>>());
            assert_eq!(items.items_count(0), DatabaseKind::ALL.len());
            items.perform_search("sq", window, cx).detach();
            assert_eq!(items.items_count(0), 2);
            assert_eq!(items.item(IndexPath::new(0)).map(|i| i.0), Some(DatabaseKind::Sqlite));
            items.perform_search("", window, cx).detach();
            assert_eq!(items.items_count(0), DatabaseKind::ALL.len());
        });
    }
}
