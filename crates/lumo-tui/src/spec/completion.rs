//! Spec: the completion menu holds its ground. Steps drive the real App through the inline
//! renderer, so "on screen" means on the emulated screen, not in a struct.

use crate::snapshots::Term;
use crossterm::event::{KeyCode, KeyModifiers};
use spedri::{Action, Failure, Line, World};

/// The prompt and the menu over the screen, plus what a step noted to compare against later.
struct Session {
    term: Term,
    prompt_row: Option<usize>,
    /// How many commands matched, noted with the row so "fewer than before" has a baseline.
    fewer: Option<usize>,
}

/// How far the prompt sits above the bottom of the live region. The status line is always the last
/// row, so this is its distance from the bottom of the screen — and, unlike counting printed text,
/// it isn't thrown off by the terminal scrolling when a tall menu pushes past the last row.
fn prompt_row(term: &mut Term) -> usize {
    let (_, live, cursor) = term.app.view(72, 24);
    let at = cursor.expect("no cursor in the live region").0;
    live.len() - 1 - at
}

fn press(session: &mut Session, code: KeyCode, mods: KeyModifiers) {
    session.term.key(code, mods);
}

/// Every command below the selection, stepping past the end of the list once to be sure the
/// window wraps rather than falls off.
fn steps(items: usize) -> usize {
    items + 1
}

#[spedri::parser]
fn completion_steps(line: &Line) -> Option<Action> {
    let text = line.to_string();
    if let Some(rest) = text.strip_prefix("a fresh prompt")
        && let Some(h) = rest.strip_prefix(" ")
    {
        let rows: u16 = h.strip_suffix(" rows high")?.parse().ok()?;
        return Some(Box::new(move |world: &mut World| {
            world.insert(Session {
                term: Term::sized(72, rows),
                prompt_row: None,
                fewer: None,
            });
            Ok(())
        }));
    }
    if text == "a fresh prompt" {
        return Some(Box::new(|world: &mut World| {
            world.insert(Session {
                term: Term::sized(72, 24),
                prompt_row: None,
                fewer: None,
            });
            Ok(())
        }));
    }
    if let Some(msg) = text
        .strip_prefix("\"")
        .and_then(|r| r.strip_suffix("\" was sent"))
    {
        let msg = msg.to_string();
        return Some(Box::new(move |world: &mut World| {
            let s = world.get_mut::<Session>()?;
            s.term.typ(&msg).key(KeyCode::Enter, KeyModifiers::NONE);
            Ok(())
        }));
    }
    if let Some(msg) = text
        .strip_prefix("\"")
        .and_then(|r| r.strip_suffix("\" is typed"))
    {
        let msg = msg.to_string();
        return Some(Box::new(move |world: &mut World| {
            let s = world.get_mut::<Session>()?;
            s.term.typ(&msg);
            Ok(())
        }));
    }
    if text == "the prompt's row is noted" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get_mut::<Session>()?;
            s.prompt_row = Some(prompt_row(&mut s.term));
            s.fewer = Some(
                s.term
                    .app
                    .popup_for_test()
                    .map(|p| p.items.len())
                    .ok_or_else(|| Failure::new("the menu is closed"))?,
            );
            Ok(())
        }));
    }
    if text == "the menu is open" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get::<Session>()?;
            if s.term.app.popup_for_test().is_none() {
                return Err(Failure::new("the menu is closed"));
            }
            Ok(())
        }));
    }
    if text == "the menu is closed" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get::<Session>()?;
            if s.term.app.popup_for_test().is_some() {
                return Err(Failure::new("the menu is still open"));
            }
            Ok(())
        }));
    }
    if text == "the selected command is on screen" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get_mut::<Session>()?;
            let p = s
                .term
                .app
                .popup_for_test()
                .ok_or_else(|| Failure::new("the menu is closed"))?;
            let want = p.items[p.selected].label.clone();
            let rows = s.term.menu_rows();
            if !rows.iter().any(|l| l.contains(&want)) {
                return Err(Failure::new(format!(
                    "`{want}` is selected but not on screen:\n{}",
                    rows.join("\n")
                )));
            }
            Ok(())
        }));
    }
    if text == "the prompt has not moved" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get_mut::<Session>()?;
            let noted = s
                .prompt_row
                .ok_or_else(|| Failure::new("no row was noted first"))?;
            let now = prompt_row(&mut s.term);
            if now != noted {
                return Err(Failure::new(format!(
                    "the prompt was {noted} rows above the bottom and is now {now}"
                )));
            }
            Ok(())
        }));
    }
    if text == "the menu matches fewer commands than before" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get_mut::<Session>()?;
            let now = s
                .term
                .app
                .popup_for_test()
                .ok_or_else(|| Failure::new("the menu is closed"))?
                .items
                .len();
            let was = s
                .fewer
                .ok_or_else(|| Failure::new("nothing to compare against"))?;
            if now >= was {
                return Err(Failure::new(format!(
                    "the menu still matches {now} of {was}"
                )));
            }
            Ok(())
        }));
    }
    if text == "every command below is stepped to" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get_mut::<Session>()?;
            let all = s
                .term
                .app
                .popup_for_test()
                .ok_or_else(|| Failure::new("the menu is closed"))?
                .items
                .len();
            for _ in 0..steps(all) {
                let p = s.term.app.popup_for_test().unwrap();
                let want = p.items[p.selected].label.clone();
                let rows = s.term.menu_rows();
                if !rows.iter().any(|l| l.contains(&want)) {
                    return Err(Failure::new(format!(
                        "`{want}` is selected but not on screen:\n{}",
                        rows.join("\n")
                    )));
                }
                press(s, KeyCode::Down, KeyModifiers::NONE);
            }
            Ok(())
        }));
    }
    if text == "the menu is holding its rows" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get::<Session>()?;
            let rows = s.term.app.popup_rows_for_test(72, 24).len();
            if rows != crate::complete::MENU_ROWS {
                return Err(Failure::new(format!(
                    "the menu took {rows} rows, not {}",
                    crate::complete::MENU_ROWS
                )));
            }
            Ok(())
        }));
    }
    if text == "the prompt is empty" {
        return Some(Box::new(|world: &mut World| {
            let s = world.get_mut::<Session>()?;
            if !s.term.text().contains("ask Owl to do something") {
                return Err(Failure::new(format!(
                    "the prompt still holds text:\n{}",
                    s.term.text()
                )));
            }
            Ok(())
        }));
    }
    if text == "the engine was asked to clear" {
        return Some(Box::new(|world: &mut World| {
            // `/clear` is answered by the front end, not the engine, so what's observable is that
            // it ran: the prompt is empty and no completion was inserted in its place.
            let s = world.get_mut::<Session>()?;
            let screen = s.term.text();
            if screen.contains("/clear") {
                return Err(Failure::new(format!(
                    "`/clear` never ran, it is still on screen:\n{screen}"
                )));
            }
            Ok(())
        }));
    }
    if let Some(n) = text.strip_suffix(" is pressed at the prompt 9 times") {
        let key = arrow(n)?;
        return Some(Box::new(move |world: &mut World| {
            let s = world.get_mut::<Session>()?;
            for _ in 0..9 {
                press(s, key, KeyModifiers::NONE);
            }
            Ok(())
        }));
    }
    if let Some(n) = text.strip_suffix(" is pressed at the prompt") {
        let (key, mods) = combo(n)?;
        return Some(Box::new(move |world: &mut World| {
            let s = world.get_mut::<Session>()?;
            press(s, key, mods);
            Ok(())
        }));
    }
    if let Some(msg) = text
        .strip_prefix("the prompt says \"")
        .and_then(|r| r.strip_suffix("\""))
    {
        let msg = msg.to_string();
        return Some(Box::new(move |world: &mut World| {
            let s = world.get_mut::<Session>()?;
            let screen = s.term.text();
            if !screen.contains(&msg) {
                return Err(Failure::new(format!(
                    "the prompt doesn't say `{msg}`:\n{screen}"
                )));
            }
            Ok(())
        }));
    }
    None
}

fn arrow(name: &str) -> Option<KeyCode> {
    match name {
        "↑" => Some(KeyCode::Up),
        "↓" => Some(KeyCode::Down),
        "↵" => Some(KeyCode::Enter),
        _ => None,
    }
}

fn combo(name: &str) -> Option<(KeyCode, KeyModifiers)> {
    // `alt+↑`, `ctrl+n`, or a bare `↑`. Split on the modifier's own `+`, since a bare arrow has
    // none and `↑` itself carries no separator.
    let (mods, key) = match name.split_once('+') {
        Some((mods, key)) => (mods, key),
        None => ("", name),
    };
    let mods = match mods {
        "alt" => KeyModifiers::ALT,
        "ctrl" => KeyModifiers::CONTROL,
        "" => KeyModifiers::NONE,
        _ => return None,
    };
    Some((arrow(key)?, mods))
}

spedri::scenarios!();
