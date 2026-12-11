//! `/mcp`: the MCP servers, whether each works, and adding, signing in to, turning off and
//! removing them, over the conversation like the review. The front end does the work through
//! [`Connectors`]; this only draws and asks.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Something to fill in when adding a server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub hint: String,
    /// Shown as dots, and kept in the keychain.
    pub secret: bool,
    pub default: String,
    /// `(value, label)` to pick from, the default first; empty for free text.
    pub choices: Vec<(String, String)>,
    pub optional: bool,
}

/// A server that can be added: one of the connectors the front end knows, or one of the
/// user's own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    /// What must be in place first.
    pub requires: String,
    /// Set up already.
    pub added: bool,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Health {
    Connected { tools: usize },
    NeedsSignIn(String),
    Failed(String),
    Off,
}

/// A configured server, as `/mcp` lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub name: String,
    pub display_name: String,
    /// Where it's set up: "user", "project" or "Lumo Desktop".
    pub origin: String,
    /// Its URL or command.
    pub target: String,
    pub health: Health,
    /// It signs in with OAuth in the browser.
    pub can_sign_in: bool,
    pub signed_in: bool,
    /// It's in the user's or the project's file, so it can be removed.
    pub removable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Add {
        preset: String,
        values: BTreeMap<String, String>,
    },
    SignIn(String),
    SignOut(String),
    SetEnabled(String, bool),
    Remove(String),
}

impl Action {
    /// Whether the session's servers change, so its tools need reloading.
    pub fn changes_servers(&self) -> bool {
        !matches!(self, Action::SignOut(_))
    }
}

/// Progress while an action runs, such as a sign-in link to open.
pub type Say = Arc<dyn Fn(String) + Send + Sync>;
pub type Pending<T> = Pin<Box<dyn Future<Output = T> + Send>>;

pub trait Connectors: Send + Sync {
    /// What can be added, in the order to show it.
    fn presets(&self) -> Vec<Preset>;
    /// The configured servers, each connected to see whether it works.
    fn rows(&self) -> Pending<Vec<Row>>;
    /// Do `action`; what to tell the user when it's done.
    fn act(&self, action: Action, say: Say) -> Pending<Result<String, String>>;
}

// ---------------------------------------------------------------- the panel

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::mpsc::UnboundedSender;

use crate::screen::Frame;
use crate::text::{sanitize, truncate, wrap};
use crate::theme;

/// What finished in the background.
pub enum Update {
    Rows(Vec<Row>),
    Say(String),
    Done {
        result: Result<String, String>,
        reload: bool,
    },
}

/// What the app should do after a key.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Stay,
    Close,
}

enum View {
    List,
    Server {
        name: String,
        at: usize,
        confirm: bool,
    },
    Catalog {
        at: usize,
        filter: String,
    },
    Form(Form),
    Busy {
        title: String,
        said: Vec<String>,
    },
}

struct Form {
    preset: Preset,
    values: Vec<String>,
    /// The field being filled in; one past the last is the Connect button.
    at: usize,
    error: Option<String>,
}

impl Form {
    fn new(preset: Preset) -> Self {
        let values = (preset.fields.iter())
            .map(|f| match f.choices.first() {
                Some((v, _)) if f.default.is_empty() => v.clone(),
                _ => f.default.clone(),
            })
            .collect();
        Self {
            preset,
            values,
            at: 0,
            error: None,
        }
    }

    fn missing(&self) -> Option<usize> {
        (self.preset.fields.iter().zip(&self.values))
            .position(|(f, v)| !f.optional && v.trim().is_empty())
    }

    fn cycle(&mut self, by: isize) {
        let Some(f) = self.preset.fields.get(self.at) else {
            return;
        };
        if f.choices.is_empty() {
            return;
        }
        let n = f.choices.len() as isize;
        let now = f
            .choices
            .iter()
            .position(|(v, _)| *v == self.values[self.at])
            .unwrap_or(0) as isize;
        self.values[self.at] = f.choices[((now + by).rem_euclid(n)) as usize].0.clone();
    }
}

pub struct Panel {
    connectors: Arc<dyn Connectors>,
    tx: UnboundedSender<Update>,
    rows: Option<Vec<Row>>,
    presets: Vec<Preset>,
    view: View,
    at: usize,
    banner: Option<(String, bool)>,
    /// The form of the add that's running, to go back to if it fails.
    last_form: Option<Form>,
    /// Which row of the last drawing shows which entry (list or server view), for clicks.
    drawn: std::cell::RefCell<Vec<(usize, usize)>>,
}

/// The rows of the catalog: categories and the presets under them, with filtering.
enum Item<'a> {
    Heading(&'a str),
    Preset(usize, &'a Preset),
}

impl Panel {
    pub fn new(connectors: Arc<dyn Connectors>, tx: UnboundedSender<Update>) -> Self {
        let presets = connectors.presets();
        let mut p = Self {
            connectors,
            tx,
            rows: None,
            presets,
            view: View::List,
            at: 0,
            banner: None,
            last_form: None,
            drawn: Default::default(),
        };
        p.refresh();
        p
    }

    /// Open on the catalog, as `/mcp add` does.
    pub fn adding(self) -> Self {
        self.adding_for("")
    }

    /// The list of servers to add, already searched for `filter` (`/mcp add zendesk`).
    pub fn adding_for(mut self, filter: &str) -> Self {
        self.view = match self.presets.as_slice() {
            [_] => self.to_add(),
            _ => View::Catalog {
                at: 0,
                filter: filter.trim().to_lowercase(),
            },
        };
        self
    }

    /// Where "add a server" starts: the form when there is only one kind of server to add (a
    /// server of your own), otherwise the list of kinds.
    fn to_add(&self) -> View {
        match self.presets.as_slice() {
            [only] => View::Form(Form::new(only.clone())),
            _ => View::Catalog {
                at: 0,
                filter: String::new(),
            },
        }
    }

    fn refresh(&mut self) {
        self.rows = None;
        let (c, tx) = (self.connectors.clone(), self.tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(Update::Rows(c.rows().await));
        });
    }

    fn run(&mut self, title: String, action: Action) {
        let reload = action.changes_servers();
        let (c, tx) = (self.connectors.clone(), self.tx.clone());
        let say_tx = tx.clone();
        let say: Say = Arc::new(move |m| {
            let _ = say_tx.send(Update::Say(m));
        });
        self.view = View::Busy {
            title,
            said: vec![],
        };
        tokio::spawn(async move {
            let result = c.act(action, say).await;
            let reload = reload && result.is_ok();
            let _ = tx.send(Update::Done { result, reload });
        });
    }

    /// Take something that finished; whether the session's servers should be reloaded.
    pub fn on_update(&mut self, u: Update) -> bool {
        match u {
            Update::Rows(rows) => {
                self.at = self.at.min(rows.len());
                self.rows = Some(rows);
                false
            }
            Update::Say(m) => {
                if let View::Busy { said, .. } = &mut self.view {
                    said.push(m);
                }
                false
            }
            Update::Done { result, reload } => {
                let back_to_form = result.is_err() && matches!(self.view, View::Busy { .. });
                match result {
                    Ok(m) => self.banner = Some((m, false)),
                    Err(e) => self.banner = Some((e, true)),
                }
                if !back_to_form || !self.reopen_form() {
                    self.view = View::List;
                }
                self.presets = self.connectors.presets();
                self.refresh();
                reload
            }
        }
    }

    /// After a failed add, go back to its form with the error, so nothing is typed again.
    fn reopen_form(&mut self) -> bool {
        let Some(form) = self.last_form.take() else {
            return false;
        };
        let mut form = form;
        form.error = self.banner.take().map(|(e, _)| e);
        self.view = View::Form(form);
        true
    }

    fn items<'a>(presets: &'a [Preset], filter: &str) -> Vec<Item<'a>> {
        let f = filter.to_lowercase();
        let mut out = vec![];
        let mut heading = "";
        for (i, p) in presets.iter().enumerate() {
            let hit = f.is_empty()
                || p.name.to_lowercase().contains(&f)
                || p.description.to_lowercase().contains(&f)
                || p.id.contains(&f);
            if !hit {
                continue;
            }
            if p.category != heading {
                heading = &p.category;
                out.push(Item::Heading(&p.category));
            }
            out.push(Item::Preset(i, p));
        }
        out
    }

    fn picks(presets: &[Preset], filter: &str) -> Vec<usize> {
        Self::items(presets, filter)
            .into_iter()
            .filter_map(|i| match i {
                Item::Preset(n, _) => Some(n),
                Item::Heading(_) => None,
            })
            .collect()
    }

    fn row(&self, name: &str) -> Option<&Row> {
        self.rows.as_ref()?.iter().find(|r| r.name == name)
    }

    fn server_actions(r: &Row) -> Vec<(&'static str, Action)> {
        let n = || r.name.clone();
        let mut out = vec![];
        if r.can_sign_in && r.health != Health::Off {
            let again = r.signed_in && !matches!(r.health, Health::NeedsSignIn(_));
            out.push((
                if again { "Sign in again" } else { "Sign in" },
                Action::SignIn(n()),
            ));
            if r.signed_in {
                out.push(("Sign out", Action::SignOut(n())));
            }
        }
        match r.health {
            Health::Off => out.push(("Turn on", Action::SetEnabled(n(), true))),
            _ => out.push(("Turn off", Action::SetEnabled(n(), false))),
        }
        if r.removable {
            out.push(("Remove", Action::Remove(n())));
        }
        out
    }

    pub fn paste(&mut self, text: &str) {
        if let View::Form(f) = &mut self.view
            && let Some(field) = f.preset.fields.get(f.at)
            && field.choices.is_empty()
        {
            f.values[f.at].push_str(text.trim_end_matches(['\r', '\n']));
        } else if let View::Catalog { filter, at } = &mut self.view {
            filter.push_str(text.trim());
            *at = 0;
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            return Outcome::Close;
        }
        match &mut self.view {
            View::Busy { .. } => {
                if k.code == KeyCode::Esc {
                    // It goes on in the background; its result lands in the list.
                    self.view = View::List;
                }
            }
            View::List => {
                let n = self.rows.as_ref().map_or(0, Vec::len);
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
                    KeyCode::Up | KeyCode::Char('k') => self.at = self.at.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => self.at = (self.at + 1).min(n),
                    KeyCode::Char('a') | KeyCode::Char('+') => self.view = self.to_add(),
                    KeyCode::Char('r') => self.refresh(),
                    KeyCode::Enter => match self.rows.as_ref().and_then(|r| r.get(self.at)) {
                        Some(r) => {
                            self.view = View::Server {
                                name: r.name.clone(),
                                at: 0,
                                confirm: false,
                            }
                        }
                        None if self.at >= n => self.view = self.to_add(),
                        None => {}
                    },
                    _ => {}
                }
            }
            View::Server { name, at, confirm } => {
                let Some(r) = self
                    .rows
                    .as_ref()
                    .and_then(|rs| rs.iter().find(|r| r.name == *name))
                else {
                    self.view = View::List;
                    return Outcome::Stay;
                };
                let mut actions = Self::server_actions(r);
                match k.code {
                    KeyCode::Esc | KeyCode::Left => self.view = View::List,
                    KeyCode::Up | KeyCode::Char('k') => {
                        *at = at.saturating_sub(1);
                        *confirm = false;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        *at = (*at + 1).min(actions.len());
                        *confirm = false;
                    }
                    KeyCode::Enter if *at >= actions.len() => self.view = View::List,
                    KeyCode::Enter => {
                        let (label, action) = actions.swap_remove(*at);
                        if matches!(action, Action::Remove(_)) && !*confirm {
                            *confirm = true;
                            return Outcome::Stay;
                        }
                        let title = format!("{label}: {}", r.display_name);
                        self.run(title, action);
                    }
                    _ => {}
                }
            }
            View::Catalog { at, filter } => {
                let picks = Self::picks(&self.presets, filter);
                match k.code {
                    KeyCode::Esc if !filter.is_empty() => {
                        filter.clear();
                        *at = 0;
                    }
                    KeyCode::Esc => self.view = View::List,
                    KeyCode::Up => *at = at.saturating_sub(1),
                    KeyCode::Down => *at = (*at + 1).min(picks.len().saturating_sub(1)),
                    KeyCode::Backspace => {
                        filter.pop();
                        *at = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        filter.push(c);
                        *at = 0;
                    }
                    KeyCode::Enter => {
                        if let Some(&i) = picks.get(*at) {
                            let preset = self.presets[i].clone();
                            self.view = View::Form(Form::new(preset));
                        }
                    }
                    _ => {}
                }
            }
            View::Form(f) => {
                let n = f.preset.fields.len();
                let choice = f
                    .preset
                    .fields
                    .get(f.at)
                    .is_some_and(|x| !x.choices.is_empty());
                match k.code {
                    KeyCode::Esc => {
                        self.view = if self.presets.len() == 1 {
                            View::List
                        } else {
                            View::Catalog {
                                at: 0,
                                filter: String::new(),
                            }
                        }
                    }
                    KeyCode::Up | KeyCode::BackTab => f.at = f.at.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab => f.at = (f.at + 1).min(n),
                    KeyCode::Left if choice => f.cycle(-1),
                    KeyCode::Right | KeyCode::Char(' ') if choice => f.cycle(1),
                    KeyCode::Backspace if f.at < n => {
                        f.values[f.at].pop();
                    }
                    KeyCode::Char('u') if ctrl && f.at < n => f.values[f.at].clear(),
                    KeyCode::Char(c) if !ctrl && f.at < n && !choice => f.values[f.at].push(c),
                    KeyCode::Enter if f.at < n => f.at += 1,
                    KeyCode::Enter => match f.missing() {
                        Some(i) => {
                            f.error = Some(format!("{} is needed", f.preset.fields[i].label));
                            f.at = i;
                        }
                        None => {
                            let values = (f.preset.fields.iter())
                                .zip(&f.values)
                                .map(|(field, v)| (field.key.clone(), v.trim().to_string()))
                                .collect();
                            let action = Action::Add {
                                preset: f.preset.id.clone(),
                                values,
                            };
                            let title = format!("Connecting {}", f.preset.name);
                            let View::Form(form) = std::mem::replace(&mut self.view, View::List)
                            else {
                                unreachable!()
                            };
                            self.last_form = Some(Form {
                                error: None,
                                ..form
                            });
                            self.run(title, action);
                        }
                    },
                    _ => {}
                }
            }
        }
        Outcome::Stay
    }

    /// A click on `row` of the panel as last drawn: the entry there is selected. `true` if there
    /// was one (the caller then presses enter).
    pub fn select_row(&mut self, row: usize) -> bool {
        let Some(&(_, i)) = self.drawn.borrow().iter().find(|(r, _)| *r == row) else {
            return false;
        };
        match &mut self.view {
            View::List => self.at = i,
            View::Server { at, confirm, .. } => {
                if *at != i {
                    *confirm = false;
                }
                *at = i;
            }
            _ => return false,
        }
        true
    }

    pub fn render(&self, width: usize, height: usize) -> Frame {
        let width = width.max(20);
        let mut out: Vec<Line<'static>> = vec![];
        let mut cursor = None;
        self.drawn.borrow_mut().clear();
        let title = |t: &str| {
            let t = format!("── {} ", sanitize(t));
            let fill = width.saturating_sub(unicode_width::UnicodeWidthStr::width(t.as_str()));
            Line::from(vec![
                Span::styled(t, theme::bold()),
                Span::styled("─".repeat(fill), theme::muted()),
            ])
        };
        let pointer = |on: bool| {
            Span::styled(
                if on { "❯ " } else { "  " },
                theme::accent().add_modifier(Modifier::BOLD),
            )
        };
        let wrapped = |out: &mut Vec<Line<'static>>, text: &str, style: Style, indent: &str| {
            for l in text.lines() {
                let line = Line::styled(format!("{indent}{}", sanitize(l)), style);
                out.extend(wrap(&line, width));
            }
        };
        let footer: &str = match &self.view {
            View::List => {
                out.push(title("MCP servers"));
                out.push(Line::default());
                match &self.rows {
                    None => out.push(Line::styled("  Checking your servers…", theme::muted())),
                    Some(rows) if rows.is_empty() => out.push(Line::styled(
                        "  None yet. Add one to give Owl more tools.",
                        theme::muted(),
                    )),
                    Some(rows) => {
                        let w = rows
                            .iter()
                            .map(|r| r.name.chars().count())
                            .max()
                            .unwrap_or(0);
                        for (i, r) in rows.iter().enumerate() {
                            self.drawn.borrow_mut().push((out.len(), i));
                            let (mark, color, status) = health(r);
                            let line = Line::from(vec![
                                pointer(i == self.at),
                                Span::styled(format!("{mark} "), Style::default().fg(color)),
                                Span::styled(
                                    format!("{:<w$}  ", sanitize(&r.name)),
                                    if i == self.at {
                                        theme::bold()
                                    } else {
                                        Style::default()
                                    },
                                ),
                                Span::styled(format!("{} · ", r.origin), theme::muted()),
                                Span::styled(sanitize(&status), Style::default().fg(color)),
                            ]);
                            out.push(truncate(line, width));
                        }
                    }
                }
                let n = self.rows.as_ref().map_or(0, Vec::len);
                out.push(Line::default());
                self.drawn.borrow_mut().push((out.len(), n));
                out.push(Line::from(vec![
                    pointer(self.at >= n && self.rows.is_some()),
                    Span::styled("+ Add a server", theme::accent()),
                    Span::styled(
                        "  by its web address or the command that starts it",
                        theme::muted(),
                    ),
                ]));
                if let Some((m, error)) = &self.banner {
                    out.push(Line::default());
                    let style =
                        Style::default().fg(if *error { theme::err() } else { theme::ok() });
                    wrapped(&mut out, m, style, "  ");
                }
                "↑↓ select · enter open · a add · r check again · esc close"
            }
            View::Server { name, at, confirm } => {
                let Some(r) = self.row(name) else {
                    return (vec![title(name)], None);
                };
                out.push(title(&r.display_name));
                out.push(Line::default());
                if !r.target.is_empty() {
                    wrapped(&mut out, &r.target, theme::muted(), "  ");
                }
                let mut facts = vec![format!("set up in {}", r.origin)];
                if r.signed_in {
                    facts.push("signed in".into());
                }
                out.push(Line::styled(
                    format!("  {}", facts.join(" · ")),
                    theme::muted(),
                ));
                let (mark, color, status) = health(r);
                wrapped(
                    &mut out,
                    &format!("{mark} {status}"),
                    Style::default().fg(color),
                    "  ",
                );
                out.push(Line::default());
                let actions = Self::server_actions(r);
                for (i, (label, a)) in actions.iter().enumerate() {
                    self.drawn.borrow_mut().push((out.len(), i));
                    let text = match a {
                        Action::Remove(_) if *confirm && i == *at => {
                            "Remove — press enter again to remove it, with its secrets"
                        }
                        _ => label,
                    };
                    out.push(Line::from(vec![
                        pointer(i == *at),
                        Span::styled(
                            text.to_string(),
                            if i == *at {
                                theme::bold()
                            } else {
                                Style::default()
                            },
                        ),
                    ]));
                }
                self.drawn.borrow_mut().push((out.len(), actions.len()));
                out.push(Line::from(vec![
                    pointer(*at >= actions.len()),
                    Span::styled("Back", theme::muted()),
                ]));
                "↑↓ select · enter do it · esc back"
            }
            View::Catalog { at, filter } => {
                out.push(title("Add an MCP server"));
                out.push(Line::from(vec![
                    Span::styled("  Find: ", theme::muted()),
                    Span::raw(sanitize(filter)),
                ]));
                cursor = Some((
                    1,
                    8 + unicode_width::UnicodeWidthStr::width(filter.as_str()),
                ));
                out.push(Line::default());
                let picks = Self::picks(&self.presets, filter);
                let chosen = picks.get(*at).copied();
                let items = Self::items(&self.presets, filter);
                let w = self
                    .presets
                    .iter()
                    .map(|p| p.name.chars().count())
                    .max()
                    .unwrap_or(0);
                let mut lines = vec![];
                let mut chosen_row = 0;
                for item in items {
                    match item {
                        Item::Heading(h) => lines.push(Line::styled(
                            format!("  {h}"),
                            theme::muted().add_modifier(Modifier::BOLD),
                        )),
                        Item::Preset(i, p) => {
                            if Some(i) == chosen {
                                chosen_row = lines.len();
                            }
                            let mut spans = vec![
                                Span::raw("  "),
                                pointer(Some(i) == chosen),
                                Span::styled(
                                    format!("{:<w$}  ", p.name),
                                    if Some(i) == chosen {
                                        theme::bold()
                                    } else {
                                        Style::default()
                                    },
                                ),
                                Span::styled(sanitize(&p.description), theme::muted()),
                            ];
                            if p.added {
                                spans.push(Span::styled(
                                    "  ✔ added",
                                    Style::default().fg(theme::ok()),
                                ));
                            }
                            lines.push(truncate(Line::from(spans), width));
                        }
                    }
                }
                if lines.is_empty() {
                    lines.push(Line::styled(
                        "  Nothing matches; esc clears the search.",
                        theme::muted(),
                    ));
                }
                let room = height.saturating_sub(out.len() + 2).max(1);
                let top = chosen_row
                    .saturating_sub(room.saturating_sub(2))
                    .min(lines.len().saturating_sub(room));
                out.extend(lines.into_iter().skip(top).take(room));
                "type to find · ↑↓ select · enter set up · esc back"
            }
            View::Form(f) => {
                out.push(title(&format!("Connect {}", f.preset.name)));
                out.push(Line::default());
                wrapped(&mut out, &f.preset.description, theme::muted(), "  ");
                if !f.preset.requires.is_empty() {
                    wrapped(
                        &mut out,
                        &format!("Needs {}.", f.preset.requires),
                        Style::default().fg(theme::warn()),
                        "  ",
                    );
                }
                out.push(Line::default());
                let w = f
                    .preset
                    .fields
                    .iter()
                    .map(|x| x.label.chars().count())
                    .max()
                    .unwrap_or(0);
                for (i, (field, v)) in f.preset.fields.iter().zip(&f.values).enumerate() {
                    let on = i == f.at;
                    let shown = if !field.choices.is_empty() {
                        let label = field
                            .choices
                            .iter()
                            .find(|(c, _)| c == v)
                            .map_or(v.as_str(), |(_, l)| l.as_str());
                        format!("‹ {} ›", sanitize(label))
                    } else if field.secret {
                        "•".repeat(v.chars().count())
                    } else {
                        sanitize(v)
                    };
                    let placeholder = v.is_empty() && field.choices.is_empty();
                    let prefix = format!("{:<w$}  ", field.label);
                    let mut spans = vec![
                        pointer(on),
                        Span::styled(
                            prefix.clone(),
                            if on { theme::bold() } else { theme::muted() },
                        ),
                    ];
                    if placeholder && !on {
                        spans.push(Span::styled(
                            if field.optional {
                                "(optional)"
                            } else {
                                "(needed)"
                            },
                            theme::muted(),
                        ));
                    } else {
                        spans.push(Span::raw(shown.clone()));
                    }
                    if on && field.choices.is_empty() {
                        cursor = Some((
                            out.len(),
                            2 + unicode_width::UnicodeWidthStr::width(prefix.as_str())
                                + unicode_width::UnicodeWidthStr::width(shown.as_str()),
                        ));
                    }
                    out.push(truncate(Line::from(spans), width));
                    if on && !field.hint.is_empty() {
                        wrapped(&mut out, &field.hint, theme::muted(), &" ".repeat(w + 4));
                    }
                }
                out.push(Line::default());
                let on = f.at >= f.preset.fields.len();
                out.push(Line::from(vec![
                    pointer(on),
                    Span::styled(
                        " Connect ",
                        if on {
                            theme::accent().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                        } else {
                            theme::accent()
                        },
                    ),
                ]));
                if let Some(e) = &f.error {
                    out.push(Line::default());
                    wrapped(&mut out, e, Style::default().fg(theme::err()), "  ");
                }
                "tab ↑↓ move · ←→ choose · enter next / connect · esc back"
            }
            View::Busy { title: t, said } => {
                out.push(title(t));
                out.push(Line::default());
                if said.is_empty() {
                    out.push(Line::styled("  Working…", theme::muted()));
                }
                for m in said {
                    wrapped(&mut out, m, Style::default(), "  ");
                }
                "esc leaves it running in the background"
            }
        };
        if let Some((row, _)) = cursor
            && row >= height.saturating_sub(1)
        {
            cursor = None;
        }
        out.truncate(height.saturating_sub(1));
        out.resize(height.saturating_sub(1), Line::default());
        out.push(Line::styled(footer.to_string(), theme::muted()));
        (out, cursor)
    }
}

/// A server's mark, colour and what to say about it.
fn health(r: &Row) -> (&'static str, ratatui::style::Color, String) {
    match &r.health {
        Health::Connected { tools } => (
            "✔",
            theme::ok(),
            format!("{tools} tool{}", if *tools == 1 { "" } else { "s" }),
        ),
        Health::NeedsSignIn(_) if r.can_sign_in => {
            ("⚠", theme::warn(), "needs you to sign in".into())
        }
        Health::NeedsSignIn(m) => ("⚠", theme::warn(), m.clone()),
        Health::Failed(m) => ("✘", theme::err(), m.clone()),
        Health::Off => ("○", theme::muted_fg(), "off".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        acted: Mutex<Vec<Action>>,
    }

    impl Connectors for Fake {
        fn presets(&self) -> Vec<Preset> {
            vec![
                Preset {
                    id: "slack".into(),
                    name: "Slack".into(),
                    description: "Messages".into(),
                    category: "Communication".into(),
                    fields: vec![],
                    ..Default::default()
                },
                Preset {
                    id: "proton_mail".into(),
                    name: "Proton Mail".into(),
                    description: "Mail through Bridge".into(),
                    category: "Communication".into(),
                    requires: "Proton Mail Bridge".into(),
                    fields: vec![
                        Field {
                            key: "BRIDGE_PASSWORD".into(),
                            label: "Bridge password".into(),
                            secret: true,
                            ..Default::default()
                        },
                        Field {
                            key: "scope".into(),
                            label: "Use it in".into(),
                            choices: vec![
                                ("user".into(), "all your projects".into()),
                                ("project".into(), "this project".into()),
                            ],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ]
        }

        fn rows(&self) -> Pending<Vec<Row>> {
            Box::pin(async {
                vec![Row {
                    name: "atlassian".into(),
                    display_name: "Atlassian".into(),
                    origin: "user".into(),
                    target: "https://mcp.atlassian.com/v2/mcp".into(),
                    health: Health::NeedsSignIn("sign in".into()),
                    can_sign_in: true,
                    signed_in: false,
                    removable: true,
                }]
            })
        }

        fn act(&self, action: Action, say: Say) -> Pending<Result<String, String>> {
            self.acted.lock().unwrap().push(action);
            say("Checking Proton Mail Bridge…".into());
            Box::pin(async { Ok("Connected to Proton Mail: 4 tools.".into()) })
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn text(p: &Panel) -> String {
        p.render(80, 24)
            .0
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn adding_for_a_name_opens_the_list_searched_for_it() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let p = Panel::new(Arc::new(Fake::default()), tx).adding_for(" Proton ");
        let shown = text(&p);
        assert!(
            shown.contains("❯ Proton Mail") && !shown.contains("Slack"),
            "{shown}"
        );
    }

    #[tokio::test]
    async fn servers_are_listed_and_one_is_added_through_its_form() {
        let fake = Arc::new(Fake::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut p = Panel::new(fake.clone(), tx);
        assert!(text(&p).contains("Checking"));
        let u = rx.recv().await.unwrap();
        assert!(!p.on_update(u));
        let shown = text(&p);
        assert!(
            shown.contains("⚠ atlassian") && shown.contains("needs you to sign in"),
            "{shown}"
        );

        p.on_key(key(KeyCode::Enter));
        assert!(text(&p).contains("Sign in"), "{}", text(&p));
        p.on_key(key(KeyCode::Esc));

        // A click on a row selects it (the panel then presses enter).
        let row = text(&p)
            .lines()
            .position(|l| l.contains("+ Add a server"))
            .unwrap();
        assert!(p.select_row(row));
        assert!(text(&p).contains("❯ + Add a server"), "{}", text(&p));
        assert!(!p.select_row(0), "the title is not a row");
        let row = text(&p)
            .lines()
            .position(|l| l.contains("atlassian"))
            .unwrap();
        assert!(p.select_row(row));
        assert!(text(&p).contains("❯ ⚠ atlassian"), "{}", text(&p));

        p.on_key(key(KeyCode::Char('a')));
        for c in "proton".chars() {
            p.on_key(key(KeyCode::Char(c)));
        }
        let shown = text(&p);
        assert!(
            shown.contains("❯ Proton Mail") && !shown.contains("Slack"),
            "{shown}"
        );
        p.on_key(key(KeyCode::Enter));
        assert!(text(&p).contains("Needs Proton Mail Bridge."));

        p.on_key(key(KeyCode::Tab));
        p.on_key(key(KeyCode::Tab));
        p.on_key(key(KeyCode::Enter));
        assert!(
            text(&p).contains("Bridge password is needed"),
            "{}",
            text(&p)
        );
        p.paste("hunter2\n");
        assert!(text(&p).contains("•••••••") && !text(&p).contains("hunter2"));
        p.on_key(key(KeyCode::Tab));
        p.on_key(key(KeyCode::Right));
        assert!(text(&p).contains("‹ this project ›"));
        p.on_key(key(KeyCode::Tab));
        p.on_key(key(KeyCode::Enter));
        assert!(text(&p).contains("Connecting Proton Mail"));

        let mut reload = false;
        while let Ok(Some(u)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
        {
            reload |= p.on_update(u);
        }
        assert!(reload, "the session picks the new server up");
        assert!(
            text(&p).contains("Connected to Proton Mail: 4 tools."),
            "{}",
            text(&p)
        );
        let acted = fake.acted.lock().unwrap();
        let Action::Add { preset, values } = &acted[0] else {
            panic!("{acted:?}")
        };
        assert_eq!(preset, "proton_mail");
        assert_eq!(values["BRIDGE_PASSWORD"], "hunter2");
        assert_eq!(values["scope"], "project");
        drop(acted);
        assert_eq!(p.on_key(key(KeyCode::Esc)), Outcome::Close);
    }
}
