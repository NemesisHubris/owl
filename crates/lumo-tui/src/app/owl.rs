//! Owl's additions to the slash commands: pickers for the lists that used to scroll away as
//! text, the commands Claude Code and Codex share that Lumo Code lacked, and a few aliases.
//! Built-in commands still win name clashes; this is asked first only for names it owns.

use std::time::SystemTime;

use super::*;
use crate::picker::{Picker, Row};

/// What choosing a row in the open picker does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum PickerKind {
    Resume,
    Skills,
    Plugins,
    Extensions,
    Hooks,
    Permissions,
    /// Options of one command: choosing one runs `/<command> <option>`.
    Choice(&'static str),
    Models,
    Config,
}

fn ago(t: SystemTime) -> String {
    let secs = t.elapsed().map_or(0, |d| d.as_secs());
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

impl App {
    /// Handle `name` if Owl owns it. `false` leaves it to the built-in commands.
    pub(super) fn owl_command(&mut self, name: &str, arg: &str) -> bool {
        match name {
            "/resume" | "/continue" | "/sessions" => self.pick_session(),
            "/new" => self.relaunch(None),
            "/skills" => self.pick_skills(),
            "/plugins" => self.pick_plugins(),
            "/extensions" => self.pick_extensions(),
            "/hooks" => self.pick_hooks(),
            "/permissions" | "/mode" if arg.is_empty() => self.pick_permissions(),
            "/model" if arg.is_empty() && !self.models.is_empty() => self.pick_models(),
            "/config" if arg.is_empty() => self.pick_config(),
            "/privacy" | "/terse" | "/details" | "/sign" | "/sound" | "/theme" | "/pane"
                if arg.is_empty() && self.pick_choice(name) => {}
            "/permissions" => self.command(&format!("/mode {arg}")),
            "/plan" => {
                self.send(Control::SetMode { mode: Mode::Plan });
                if !arg.is_empty() {
                    self.submit_text(arg.to_string(), false);
                }
            }
            "/status" => self.show_status(),
            "/stop" => {
                if self.running {
                    self.send(Control::Interrupt);
                } else {
                    self.note("nothing is running");
                }
            }
            "/diff" => self.open_review(),
            "/branch" => self.send(Control::Fork { rewind: None }),
            "/cost" | "/stats" => self.show_usage(),
            "/copy" => self.copy_reply(arg),
            "/export" => self.export(arg),
            "/init" => self.submit_text(INIT_PROMPT.to_string(), false),
            "/goal" if arg.is_empty() => self.error("usage: /goal <what to get done>"),
            "/goal" => self.submit_text(
                format!(
                    "Goal: {arg}\n\nWork toward this goal until it is done. Check your work \
                     (run tests or the program where you can) before you say it is finished, \
                     and say plainly if something is left."
                ),
                false,
            ),
            "/recap" => self.submit_text(RECAP_PROMPT.to_string(), false),
            "/config" => self.config(arg),
            _ => return false,
        }
        true
    }

    fn open_picker(&mut self, kind: PickerKind, picker: Picker) {
        self.picker = Some((kind, picker));
    }

    fn pick_session(&mut self) {
        let root = self
            .info
            .as_ref()
            .map(|i| i.root.clone())
            .unwrap_or_default();
        let here = self.info.as_ref().map(|i| i.path.clone());
        let rows = lumo_core::session::list(&root)
            .into_iter()
            .map(|s| Row {
                current: here.as_deref() == Some(s.path.as_path()),
                id: s.id.clone(),
                label: s.title.clone(),
                detail: format!("{} entries · {}", s.entries, s.model),
                tag: ago(s.modified),
            })
            .collect();
        self.open_picker(
            PickerKind::Resume,
            Picker::new(
                "Resume a session",
                "resume",
                "no sessions in this project yet",
                rows,
            ),
        );
    }

    fn pick_skills(&mut self) {
        let mut rows: Vec<Row> = self
            .context
            .skills
            .iter()
            .map(|s| Row {
                id: format!("skill:{}", s.info.name),
                label: s.info.name.clone(),
                detail: first_sentence(&sanitize(&s.info.description)),
                tag: s.scope.label().into(),
                current: false,
            })
            .collect();
        rows.extend(self.templates().map(|t| Row {
            id: format!("prompt:{}", t.name),
            label: format!("/{}", t.name),
            detail: first_sentence(&sanitize(&t.description)),
            tag: format!("prompt · {}", t.scope.label()),
            current: false,
        }));
        self.open_picker(
            PickerKind::Skills,
            Picker::new(
                "Skills and prompts",
                "show",
                "no skills yet: add one as .lumo/skills/<name>/SKILL.md",
                rows,
            ),
        );
    }

    fn pick_plugins(&mut self) {
        let rows = self
            .context
            .plugins
            .iter()
            .map(|p| Row {
                id: p.name.clone(),
                label: p.name.clone(),
                detail: if p.description.is_empty() {
                    p.version.clone().unwrap_or_default()
                } else {
                    first_sentence(&sanitize(&p.description))
                },
                tag: p.scope.label().into(),
                current: false,
            })
            .collect();
        self.open_picker(
            PickerKind::Plugins,
            Picker::new(
                "Plugins",
                "show",
                "no plugins: `owl plugin add <git url>` installs one",
                rows,
            ),
        );
    }

    fn pick_extensions(&mut self) {
        let rows = self
            .context
            .extensions
            .iter()
            .map(|e| Row {
                id: e.name.clone(),
                label: e.name.clone(),
                detail: format!("{} tool{}", e.tools.len(), if e.tools.len() == 1 { "" } else { "s" }),
                tag: e.scope.label().into(),
                current: false,
            })
            .collect();
        self.open_picker(
            PickerKind::Extensions,
            Picker::new(
                "Extensions",
                "show",
                "none: add one as .lumo/extensions/<name>/extension.json",
                rows,
            ),
        );
    }

    fn pick_hooks(&mut self) {
        let rows = self
            .context
            .hooks
            .list
            .iter()
            .enumerate()
            .map(|(i, h)| Row {
                id: i.to_string(),
                label: match &h.matcher {
                    Some(m) => format!("{} {m}", h.event.name()),
                    None => h.event.name().to_string(),
                },
                detail: sanitize(&h.command),
                tag: h
                    .source
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                current: false,
            })
            .collect();
        self.open_picker(
            PickerKind::Hooks,
            Picker::new("Hooks", "show", "no hooks configured", rows),
        );
    }

    fn pick_permissions(&mut self) {
        let rows = [
            ("ask", "asks before it edits files or runs commands"),
            ("auto-edit", "edits files by itself, asks before commands"),
            ("plan", "read-only: looks and plans, changes nothing"),
            ("yolo", "never asks (only in a project you can restore)"),
        ]
        .iter()
        .map(|(m, d)| Row {
            id: m.to_string(),
            label: m.to_string(),
            detail: d.to_string(),
            tag: String::new(),
            current: self.mode.as_str() == *m,
        })
        .collect();
        self.open_picker(
            PickerKind::Permissions,
            Picker::new("Permission mode", "switch", "", rows),
        );
    }

    /// Options for a command that takes a few fixed words, one line each, current one marked.
    /// Returns false if the command has none to offer.
    fn pick_choice(&mut self, name: &str) -> bool {
        let onoff = |now: bool, on: &str, off: &str| {
            vec![("on", on.to_string(), now), ("off", off.to_string(), !now)]
        };
        let (cmd, title, rows): (&'static str, &str, Vec<(&str, String, bool)>) = match name {
            "/privacy" => {
                let now = self.info.as_ref().is_some_and(|i| i.privacy_guard);
                (
                    "privacy",
                    "Privacy guard",
                    onoff(
                        now,
                        "mask emails, cards, keys and names before anything is sent",
                        "send text as it is",
                    ),
                )
            }
            "/terse" => {
                let now = self.info.as_ref().is_some_and(|i| i.terse);
                ("terse", "Short replies", onoff(now, "short replies, saves tokens", "full replies"))
            }
            "/details" => (
                "details",
                "Tool call details",
                onoff(self.details, "show every tool call and its output", "fold them; ctrl+o shows one"),
            ),
            "/sign" => (
                "sign",
                "Sign commits",
                onoff(
                    lumo_tools::co_author::enabled(),
                    "end commits Lumo makes with a Co-authored-by line",
                    "no credit line in commits",
                ),
            ),
            "/sound" => (
                "sound",
                "Sound",
                onoff(self.sound.is_on(), "ambient music, key ticks and a chime", "silent"),
            ),
            "/theme" => {
                let light = theme::light();
                (
                    "theme",
                    "Theme",
                    vec![
                        ("dark", "for a dark terminal".to_string(), !light),
                        ("light", "for a light terminal".to_string(), light),
                        ("auto", "follow the terminal".to_string(), false),
                    ],
                )
            }
            "/pane" => {
                let mut rows: Vec<(&str, String, bool)> = Vec::new();
                for (n, title, _) in self.mods.panes() {
                    rows.push((n.as_str(), title.clone(), false));
                }
                if rows.is_empty() {
                    return false;
                }
                rows.push(("off", "close the side pane".to_string(), false));
                ("pane", "Side pane", rows)
            }
            _ => return false,
        };
        let rows = rows
            .into_iter()
            .map(|(id, detail, current)| Row {
                id: id.to_string(),
                label: id.to_string(),
                detail,
                tag: String::new(),
                current,
            })
            .collect();
        self.open_picker(PickerKind::Choice(cmd), Picker::new(title, "choose", "", rows));
        true
    }

    fn pick_models(&mut self) {
        let rows = self
            .models
            .iter()
            .map(|m| {
                let mut facts = Vec::new();
                if let Some(n) = m.context_length {
                    facts.push(format!("{} context", context_size(n)));
                }
                if m.vision == Some(true) {
                    facts.push("images".to_string());
                }
                if m.tools == Some(false) {
                    facts.push("no tool calls".to_string());
                }
                if m.replaced_by.is_some() {
                    facts.push("deprecated".to_string());
                }
                let label = sanitize(m.label());
                Row {
                    id: m.id.clone(),
                    label: m.id.clone(),
                    detail: if label == m.id { facts.join(" · ") } else { format!("{label}  {}", facts.join(" · ")) },
                    tag: String::new(),
                    current: m.answers_to(&self.model),
                }
            })
            .collect();
        self.open_picker(PickerKind::Models, Picker::new("Model", "switch", "", rows));
    }

    fn pick_config(&mut self) {
        let onoff = |b: bool| if b { "on" } else { "off" };
        let privacy = self.info.as_ref().is_some_and(|i| i.privacy_guard);
        let terse = self.info.as_ref().is_some_and(|i| i.terse);
        let model = self.info.as_ref().map_or(String::new(), |i| i.model.clone());
        let rows = [
            ("model", "model", model),
            ("mode", "permission mode", self.mode.as_str().to_string()),
            ("privacy", "privacy guard", onoff(privacy).to_string()),
            ("terse", "short replies", onoff(terse).to_string()),
            ("details", "tool call details", onoff(self.details).to_string()),
            ("theme", "theme", if theme::light() { "light" } else { "dark" }.to_string()),
            ("sound", "sound", onoff(self.sound.is_on()).to_string()),
            ("sign", "sign commits", onoff(lumo_tools::co_author::enabled()).to_string()),
        ]
        .into_iter()
        .map(|(id, label, now)| Row {
            id: id.to_string(),
            label: label.to_string(),
            detail: now,
            tag: String::new(),
            current: false,
        })
        .collect();
        self.open_picker(PickerKind::Config, Picker::new("Settings", "change", "", rows));
    }

    /// A row was chosen in the open picker.
    pub(super) fn picked(&mut self, kind: PickerKind, id: &str) {
        match kind {
            PickerKind::Resume => {
                let same = |i: &lumo_core::SessionInfo| i.path.to_string_lossy().contains(id);
                if self.info.as_ref().is_some_and(same) {
                    return;
                }
                self.relaunch(Some(id.to_string()));
            }
            PickerKind::Permissions => self.command(&format!("/mode {id}")),
            PickerKind::Choice(cmd) => self.command(&format!("/{cmd} {id}")),
            PickerKind::Models => self.command(&format!("/model {id}")),
            PickerKind::Config => {
                if !self.pick_choice(&format!("/{id}")) {
                    self.command(&format!("/{id}"));
                }
            }
            PickerKind::Skills => {
                let (is_prompt, name) = match id.split_once(':') {
                    Some(("prompt", n)) => (true, n),
                    Some((_, n)) => (false, n),
                    None => (false, id),
                };
                if is_prompt {
                    let desc = self
                        .templates()
                        .find(|t| t.name == name)
                        .map(|t| t.description.clone())
                        .unwrap_or_default();
                    self.note(format!("/{name}: {}", sanitize(&desc)));
                } else if let Some(s) = self.context.skills.iter().find(|s| s.info.name == name) {
                    let text = format!(
                        "{} ({}): {}",
                        s.info.name,
                        s.scope.label(),
                        sanitize(&s.info.description)
                    );
                    self.note(text);
                }
            }
            PickerKind::Plugins => {
                // The long form of the old list: one plugin's whole entry.
                let keep = std::mem::take(&mut self.context.plugins);
                self.context.plugins = keep.iter().filter(|p| p.name == id).cloned().collect();
                self.show_plugins();
                self.context.plugins = keep;
            }
            PickerKind::Extensions => {
                let keep = std::mem::take(&mut self.context.extensions);
                self.context.extensions = keep.iter().filter(|e| e.name == id).cloned().collect();
                self.show_extensions();
                self.context.extensions = keep;
            }
            PickerKind::Hooks => {
                if let Some(h) = id.parse::<usize>().ok().and_then(|i| self.context.hooks.list.get(i)) {
                    let text = format!(
                        "{} · {} · from {} · timeout {} ms",
                        h.event.name(),
                        sanitize(&h.command),
                        h.source.display(),
                        h.timeout_ms.unwrap_or(60_000)
                    );
                    self.note(text);
                }
            }
        }
    }

    /// Leave for a fresh Owl session, or one that resumes `id`; the program starts it again.
    fn relaunch(&mut self, id: Option<String>) {
        if self.running {
            return self.error("a turn is running: press esc to stop it first");
        }
        self.exit = Some(crate::Exit::Relaunch(id));
    }

    fn show_status(&mut self) {
        let Some(i) = self.info.clone() else {
            return self.note("the session hasn't started yet");
        };
        let row = |k: &str, v: String| {
            Line::from(vec![
                Span::styled(format!("  {k:<12}"), theme::muted()),
                Span::raw(sanitize(&v)),
            ])
        };
        let mut lines = vec![Line::styled("Status", theme::bold())];
        lines.push(row("version", format!("Owl {}", env!("CARGO_PKG_VERSION"))));
        lines.push(row("model", format!("{} ({})", i.model, i.provider)));
        lines.push(row("mode", self.mode.as_str().to_string()));
        lines.push(row("harness", i.harness.clone()));
        lines.push(row(
            "privacy",
            if i.privacy_guard { "personal data masked" } else { "off" }.into(),
        ));
        lines.push(row("project", i.root.display().to_string()));
        lines.push(row(
            "session",
            format!("{}{}", &i.id[..i.id.len().min(8)], i.name.map_or(String::new(), |n| format!(" · {n}"))),
        ));
        if !i.mcp.is_empty() {
            lines.push(row("mcp", i.mcp.join(", ")));
        }
        lines.push(row("updates", "off (Owl never updates itself)".into()));
        lines.push(row("telemetry", "off (Owl never sends any)".into()));
        self.commit(Kind::Other, lines);
    }

    fn copy_reply(&mut self, arg: &str) {
        let n = if arg.is_empty() { Ok(1) } else { arg.parse::<usize>() };
        let Ok(n @ 1..) = n else {
            return self.error("usage: /copy [n]: the last reply, or the nth-last");
        };
        let Some(text) = self.replies.iter().rev().nth(n - 1).cloned() else {
            return self.note("no reply to copy yet");
        };
        match crate::clipboard::copy(&text, &mut std::io::stdout()) {
            Ok(()) => self.note(format!("copied {} characters", text.chars().count())),
            Err(e) => self.error(&format!("couldn't copy: {e}")),
        }
    }

    fn export(&mut self, arg: &str) {
        let Some(i) = self.info.clone() else {
            return self.note("the session hasn't started yet");
        };
        let name = if arg.is_empty() {
            format!("owl-session-{}.txt", &i.id[..i.id.len().min(8)])
        } else {
            arg.trim_matches(|c| c == '"' || c == '\'').to_string()
        };
        let path = i.root.join(&name);
        if path.exists() {
            return self.error(&format!("{name} exists already; pick another name"));
        }
        let mut text = String::new();
        for l in &self.transcript {
            for s in &l.spans {
                text.push_str(&s.content);
            }
            text.push('\n');
        }
        match std::fs::write(&path, text) {
            Ok(()) => self.note(format!("wrote the conversation to {}", path.display())),
            Err(e) => self.error(&format!("couldn't write {}: {e}", path.display())),
        }
    }

    fn config(&mut self, arg: &str) {
        if let Some((key, value)) = arg.split_once('=') {
            let (key, value) = (key.trim(), value.trim());
            return match key {
                "theme" => self.set_theme(value),
                "details" => self.command(&format!("/details {value}")),
                "sound" => self.command(&format!("/sound {value}")),
                _ => self.error("/config can set theme, details and sound; the rest is in config.json"),
            };
        }
        let row = |k: &str, v: &str, how: &str| {
            Line::from(vec![
                Span::styled(format!("  {k:<12}"), theme::accent()),
                Span::raw(format!("{v:<10}")),
                Span::styled(how.to_string(), theme::muted()),
            ])
        };
        let theme_now = if theme::light() { "light" } else { "dark" };
        let lines = vec![
            Line::styled("Settings you can change here", theme::bold()),
            row("theme", theme_now, "/config theme=light|dark|auto"),
            row(
                "details",
                if self.details { "on" } else { "off" },
                "/config details=on|off  (show every tool call)",
            ),
            row(
                "sound",
                if self.sound.is_on() { "on" } else { "off" },
                "/config sound=on|off",
            ),
            row("mode", self.mode.as_str(), "/permissions"),
            row("model", self.info.as_ref().map_or("", |i| i.model.as_str()), "/model"),
            Line::styled(
                "More (providers, plugins, search scopes) lives in ~/.lumo/config.json",
                theme::muted(),
            ),
        ];
        self.commit(Kind::Other, lines);
    }
}

const INIT_PROMPT: &str = "Look through this project and write an AGENTS.md at its root for \
future sessions: what the project is, how to build, run and test it, the layout, and the \
conventions and gotchas you can see in the code. Keep it short and only say what you can \
confirm from the files. If an instruction file already exists, improve it instead of replacing it.";

const RECAP_PROMPT: &str = "Recap this session in a few short lines: what we set out to do, \
what is done, what is still open, and the next step.";
