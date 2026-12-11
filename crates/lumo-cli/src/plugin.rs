//! `lumo plugin`: add, install, update and remove plugins, and list what they add.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use lumo_core::context::Scope;
use lumo_core::plugins::{self, Entry, Locked};
use serde_json::Map;

fn config_path(root: &Path, project: bool) -> PathBuf {
    let [(_, user), (_, project_file)] = plugins::config_files(root);
    if project { project_file } else { user }
}

pub fn list(root: &Path) -> Result<()> {
    let cx = lumo_core::context::discover(root);
    let lock = plugins::read_lock();
    if cx.plugins.is_empty() {
        println!(
            "No plugins enabled. Add one with `lumo plugin add <github:owner/repo | git URL | folder | .zip file or link>`."
        );
    }
    for p in &cx.plugins {
        let version = p
            .version
            .as_deref()
            .map_or(String::new(), |v| format!(" {v}"));
        println!(
            "{}{version}  ({}) {}",
            p.name,
            p.scope.label(),
            p.dir.display()
        );
        if !p.description.is_empty() {
            println!("  {}", p.description);
        }
        if let Some(source) = &p.source {
            let at = lock
                .get(&p.name)
                .map_or(String::new(), |l| format!(" @ {}", short(&l.commit)));
            println!("  source   {source}{at}");
        }
        for (label, items) in [
            ("MCP", p.mcp.clone()),
            ("hooks", p.hooks.iter().map(|h| h.to_string()).collect()),
            ("tools", p.tools.clone()),
            ("skills", p.skills.clone()),
            (
                "prompts",
                p.prompts.iter().map(|t| format!("/{t}")).collect(),
            ),
            (
                "ui",
                [
                    ("status line", p.ui.status.is_some()),
                    ("band", p.ui.band.is_some()),
                    ("pane", p.ui.pane.is_some()),
                ]
                .into_iter()
                .filter(|(_, on)| *on)
                .map(|(w, _)| w.to_string())
                .chain(p.ui.commands.iter().map(|c| format!("/{}", c.name)))
                .collect(),
            ),
        ] {
            if !items.is_empty() {
                println!("  {label:<8} {}", items.join(", "));
            }
        }
        for (k, v) in &p.options {
            println!("  option   {k} = {v}");
        }
    }
    if cx.memory_disabled {
        println!("\nBuilt-in memory is off (\"memory\": {{ \"builtin\": false }} in config.json).");
    }
    let warnings: Vec<_> = cx
        .warnings
        .iter()
        .filter(|w| w.contains("plugin"))
        .collect();
    if !warnings.is_empty() {
        println!();
        for w in warnings {
            println!("warning: {w}");
        }
    }
    Ok(())
}

pub fn add(root: &Path, source: &str, name: Option<&str>, project: bool) -> Result<()> {
    let config = config_path(root, project);
    let folder = match source.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(source),
    };
    let (name, entry, dir) = if folder.is_dir() {
        let dir = folder.canonicalize()?;
        let manifest = plugins::read_manifest(&dir).map_err(anyhow::Error::msg)?;
        let name = pick_name(name, manifest.name.as_deref(), &dir)?;
        // In a project's config, a folder inside the project is written relative to `.lumo/`.
        let written = match dir.strip_prefix(root) {
            Ok(inside) if project => Path::new("..").join(inside),
            _ => dir.clone(),
        };
        let entry = Entry {
            source: None,
            path: Some(written.display().to_string()),
            enabled: true,
            options: Map::new(),
        };
        (name, entry, dir)
    } else if plugins::is_archive(source) {
        add_archive(root, source, name, project)?
    } else {
        let guess = name
            .map(String::from)
            .unwrap_or_else(|| plugins::name_from_source(source));
        if !lumo_core::mcp::valid_name(&guess) {
            bail!("can't make a plugin name from `{source}`; pass --name");
        }
        let dir = plugins::install_dir(&guess).map_err(anyhow::Error::msg)?;
        if dir.exists() {
            bail!(
                "{} already exists; `lumo plugin update {guess}` updates it, or pass --name",
                dir.display()
            );
        }
        // In a project's config, the same sources as `install` allows there.
        clone(&guess, source, &dir, project)?;
        let entry = Entry {
            source: Some(source.to_string()),
            path: None,
            enabled: true,
            options: Map::new(),
        };
        (guess, entry, dir)
    };
    let manifest = plugins::read_manifest(&dir).map_err(anyhow::Error::msg)?;
    let existing = plugins::read_config(&config).map_err(anyhow::Error::msg)?;
    let mut entry = entry;
    if let Some(old) = existing.plugins.get(&name) {
        entry.options = old.options.clone();
    }
    plugins::set_entry(&config, &name, Some(&entry))?;
    if project {
        // Adding it yourself is the review that `lumo trust` asks for.
        lumo_core::trust::trust(&config)?;
        lumo_core::trust::trust(&dir.join(plugins::MANIFEST))?;
    }
    println!("Added plugin `{name}` to {}.", config.display());
    let needed: Vec<_> = manifest
        .options
        .iter()
        .filter(|(k, o)| o.required && o.default.is_none() && !entry.options.contains_key(*k))
        .collect();
    if !manifest.options.is_empty() {
        println!("\nOptions (set them under plugins.{name}.options in that file):");
        for (k, o) in &manifest.options {
            let kind = o.kind.as_deref().unwrap_or("any");
            let default = o
                .default
                .as_ref()
                .map_or(String::new(), |d| format!(", default {d}"));
            let required = if o.required { ", required" } else { "" };
            let about = match o.description.as_str() {
                "" => String::new(),
                d => format!("  {d}"),
            };
            println!("  {k:<16} {kind}{required}{default}{about}");
        }
    }
    if !needed.is_empty() {
        let keys: Vec<&str> = needed.iter().map(|(k, _)| k.as_str()).collect();
        println!(
            "\nIt won't load until you set {}. Use \"${{VAR}}\" to take a secret from the environment.",
            keys.join(", ")
        );
    }
    Ok(())
}

/// Unpack a zip archive into the plugins folder. A local archive is written by its absolute path,
/// or, in a project's config, relative to `.lumo/` when it's inside the project, as a folder is.
fn add_archive(
    root: &Path,
    source: &str,
    name: Option<&str>,
    project: bool,
) -> Result<(String, Entry, PathBuf)> {
    let bytes = crate::plugin_zip::fetch(source, None)?;
    let unpacked = crate::plugin_zip::unpack(&bytes)?;
    let manifest = plugins::read_manifest(&unpacked.root).map_err(anyhow::Error::msg)?;
    let fallback = plugins::name_from_source(source);
    let name = pick_name(name, manifest.name.as_deref(), Path::new(&fallback))?;
    let dir = plugins::install_dir(&name).map_err(anyhow::Error::msg)?;
    if dir.exists() {
        bail!(
            "{} already exists; `lumo plugin update {name}` updates it, or pass --name",
            dir.display()
        );
    }
    let written = if source.trim().starts_with("https://") {
        source.trim().to_string()
    } else {
        let path = crate::plugin_zip::local_path(source, None);
        let path = path.canonicalize().unwrap_or(path);
        match path.strip_prefix(root) {
            Ok(inside) if project => Path::new("..").join(inside).display().to_string(),
            _ => path.display().to_string(),
        }
    };
    unpacked.install(&dir)?;
    let locked = if written.starts_with("https://") {
        written.clone()
    } else {
        crate::plugin_zip::local_path(source, None)
            .canonicalize()?
            .display()
            .to_string()
    };
    lock_archive(&name, &locked, &bytes)?;
    println!("Unpacked `{name}` into {}.", dir.display());
    let entry = Entry {
        source: Some(written),
        path: None,
        enabled: true,
        options: Map::new(),
    };
    Ok((name, entry, dir))
}

fn lock_archive(name: &str, source: &str, bytes: &[u8]) -> Result<()> {
    let mut lock = plugins::read_lock();
    lock.insert(
        name.to_string(),
        Locked {
            source: source.to_string(),
            commit: crate::plugin_zip::digest(bytes),
        },
    );
    plugins::write_lock(&lock)?;
    Ok(())
}

fn pick_name(asked: Option<&str>, manifest: Option<&str>, dir: &Path) -> Result<String> {
    let name = asked.or(manifest).map(String::from).unwrap_or_else(|| {
        lumo_core::mcp::clean_name(&dir.file_name().unwrap_or_default().to_string_lossy())
    });
    if !lumo_core::mcp::valid_name(&name) {
        bail!("plugin name `{name}` must be letters, digits, - or _ (without __)");
    }
    Ok(name)
}

/// Clone the plugins from `source` that aren't installed yet. A project's config comes with the
/// repository, so its plugins are fetched only once it's trusted (`lumo trust`), as they're
/// loaded only then.
pub fn install(root: &Path) -> Result<()> {
    let (done, waiting) = install_from(root)?;
    if let Some(path) = waiting {
        println!(
            "{} isn't trusted yet, so its plugins weren't installed: review it with `lumo trust`, \
             then run `lumo plugin install` again.",
            path.display()
        );
    } else if done == 0 {
        println!("Every plugin is installed.");
    }
    Ok(())
}

/// How many plugins `install` fetched, and the project config it skipped for want of trust.
fn install_from(root: &Path) -> Result<(usize, Option<PathBuf>)> {
    let mut done = 0;
    let mut waiting = None;
    let mut yours = Vec::new();
    for (scope, path) in plugins::config_files(root) {
        let config =
            plugins::read_config(&path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        let project = scope == Scope::Project;
        if !project {
            yours.extend(config.plugins.keys().cloned());
        }
        for (name, entry) in config.plugins {
            // Your config's entry for a name is the one that loads (`plugins::configs`), so a
            // project entry for it is neither installed nor a reason to ask for trust.
            if project && yours.contains(&name) {
                continue;
            }
            let Some(source) = entry.source.as_deref().filter(|_| entry.path.is_none()) else {
                continue;
            };
            if !entry.enabled {
                continue;
            }
            if project && !lumo_core::trust::is_trusted_in(root, &path) {
                waiting = Some(path.clone());
                break;
            }
            let dir = plugins::install_dir(&name)
                .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
            if dir.join(plugins::MANIFEST).is_file() {
                continue;
            }
            if project {
                println!(
                    "`{name}` is from this project's config; it runs once you review it with \
                     `lumo trust`."
                );
            }
            if plugins::is_archive(source) {
                let base = path.parent();
                let bytes = crate::plugin_zip::fetch(source, base)?;
                crate::plugin_zip::unpack(&bytes)?.install(&dir)?;
                let locked = if source.trim().starts_with("https://") {
                    source.trim().to_string()
                } else {
                    let p = crate::plugin_zip::local_path(source, base);
                    p.canonicalize().unwrap_or(p).display().to_string()
                };
                lock_archive(&name, &locked, &bytes)?;
                println!("Unpacked `{name}` into {}.", dir.display());
            } else {
                clone(&name, source, &dir, project)?;
            }
            done += 1;
        }
    }
    Ok((done, waiting))
}

pub fn update(name: Option<&str>) -> Result<()> {
    let mut lock = plugins::read_lock();
    let names: Vec<String> = match name {
        Some(n) if lock.contains_key(n) => vec![n.to_string()],
        Some(n) => bail!("`{n}` wasn't installed from a source, so there's nothing to update"),
        None => lock.keys().cloned().collect(),
    };
    if names.is_empty() {
        println!("No plugins were installed from a source.");
    }
    for n in names {
        let dir = plugins::install_dir(&n).map_err(anyhow::Error::msg)?;
        let before = lock[&n].commit.clone();
        if plugins::is_archive(&lock[&n].source) {
            let bytes = crate::plugin_zip::fetch(&lock[&n].source, None)?;
            let after = crate::plugin_zip::digest(&bytes);
            if after == before && dir.join(plugins::MANIFEST).is_file() {
                println!("{n}: up to date");
                continue;
            }
            crate::plugin_zip::unpack(&bytes)?.install(&dir)?;
            println!(
                "{n}: {} → {} (unpacked again)",
                short(&before),
                short(&after)
            );
            let entry = lock
                .get_mut(&n)
                .ok_or_else(|| anyhow::anyhow!("`{n}` isn't in the lock"))?;
            entry.commit = after;
            continue;
        }
        plugins::check_git_source(&lock[&n].source, false).map_err(anyhow::Error::msg)?;
        let (_, reference) = plugins::git_source(&lock[&n].source);
        match &reference {
            Some(r) => {
                git(&dir, &["fetch", "--quiet", "--tags", "origin"])?;
                git(&dir, &["checkout", "--quiet", r, "--"])?;
                // A branch moves on; a tag or commit doesn't, and pulling on one fails harmlessly.
                let _ = git(&dir, &["pull", "--quiet", "--ff-only"]);
            }
            None => {
                git(&dir, &["pull", "--quiet", "--ff-only"])?;
            }
        }
        let after = head(&dir)?;
        if after == before {
            println!("{n}: up to date");
        } else {
            println!(
                "{n}: {} → {}",
                &before[..12.min(before.len())],
                &after[..12]
            );
        }
        let entry = lock
            .get_mut(&n)
            .ok_or_else(|| anyhow::anyhow!("`{n}` isn't in the lock"))?;
        entry.commit = after;
    }
    plugins::write_lock(&lock)?;
    Ok(())
}

pub fn remove(root: &Path, name: &str, project: bool) -> Result<()> {
    let config = config_path(root, project);
    let current = plugins::read_config(&config).map_err(anyhow::Error::msg)?;
    let Some(entry) = current.plugins.get(name) else {
        bail!("`{name}` isn't in {}", config.display());
    };
    plugins::set_entry(&config, name, None)?;
    println!("Removed `{name}` from {}.", config.display());
    // A name that isn't a plain one was never installed, so there's no folder to delete.
    let dir = plugins::install_dir(name).ok();
    if let Some(dir) = dir.filter(|d| entry.path.is_none() && d.is_dir()) {
        let other = plugins::read_config(&config_path(root, !project))
            .map(|c| c.plugins.contains_key(name))
            .unwrap_or(false);
        if other {
            println!(
                "Kept {}: the {} config uses it too.",
                dir.display(),
                if project { "user" } else { "project" }
            );
        } else {
            std::fs::remove_dir_all(&dir)?;
            let mut lock = plugins::read_lock();
            lock.remove(name);
            plugins::write_lock(&lock)?;
            println!("Deleted {}.", dir.display());
        }
    }
    Ok(())
}

/// Clone `source` into `dir`, check it's a plugin, and note its commit. `project` is whether the
/// source comes from a project's config, which allows only remote repositories.
fn clone(name: &str, source: &str, dir: &Path, project: bool) -> Result<()> {
    plugins::check_git_source(source, project).map_err(anyhow::Error::msg)?;
    let (url, reference) = plugins::git_source(source);
    let partial = dir.with_file_name(format!(".{name}.partial"));
    let _ = std::fs::remove_dir_all(&partial);
    if let Some(parent) = partial.parent() {
        std::fs::create_dir_all(parent)?;
    }
    println!("Cloning {url}…");
    let mut args = vec!["clone", "--quiet"];
    if reference.is_none() {
        args.extend(["--depth", "1"]);
    }
    let target = partial.display().to_string();
    // `--`: the URL and folder are never read as options.
    args.extend(["--", url.as_str(), target.as_str()]);
    let status = Command::new("git")
        .args(&args)
        .status()
        .context("couldn't run git; is it installed?")?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&partial);
        bail!("git clone {url} failed");
    }
    if let Some(r) = &reference
        && let Err(e) = git(&partial, &["checkout", "--quiet", r, "--"])
    {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(e);
    }
    if !partial.join(plugins::MANIFEST).is_file() {
        let _ = std::fs::remove_dir_all(&partial);
        bail!(
            "{url} has no {} at its top level, so it isn't a Lumo Code plugin",
            plugins::MANIFEST
        );
    }
    let commit = head(&partial)?;
    std::fs::rename(&partial, dir)?;
    let mut lock = plugins::read_lock();
    lock.insert(
        name.to_string(),
        Locked {
            source: source.to_string(),
            commit: commit.clone(),
        },
    );
    plugins::write_lock(&lock)?;
    println!(
        "Installed `{name}` at {} ({}).",
        dir.display(),
        &commit[..12]
    );
    Ok(())
}

/// A commit or an archive's digest, short.
fn short(id: &str) -> &str {
    let hex = id.strip_prefix("sha256:").unwrap_or(id);
    &hex[..12.min(hex.len())]
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("couldn't run git; is it installed?")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn head(dir: &Path) -> Result<String> {
    git(dir, &["rev-parse", "HEAD"])
}

/// `/plugins add|remove|update|enable|disable ...` inside a session: the same work as `owl plugin`,
/// with what it prints handed back as lines. Adding, removing and updating run the program's own
/// `plugin` command (so there is one implementation) with the arguments passed whole, never
/// through a shell; the source goes after `--` so it can't be read as an option.
pub fn admin(root: &Path, arg: &str) -> Result<Vec<String>> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    let Some((action, rest)) = words.split_first() else {
        bail!(
            "usage: /plugins add <source> | remove <name> | update [name] | enable <name> | disable <name>"
        );
    };
    let project = rest.contains(&"--project");
    let rest: Vec<&str> = rest.iter().copied().filter(|w| *w != "--project").collect();
    let mut args: Vec<String> = vec!["plugin".into()];
    match (*action, rest.as_slice()) {
        ("add", [source]) | ("add", [source, ..]) if !source.is_empty() => {
            args.push("add".into());
            if project {
                args.push("--project".into());
            }
            // `--name <name>` after the source.
            if let [_, "--name", name] = rest.as_slice() {
                args.extend(["--name".into(), (*name).into()]);
            }
            args.extend(["--".into(), (*source).into()]);
        }
        ("remove", [name]) => {
            args.push("remove".into());
            if project {
                args.push("--project".into());
            }
            args.extend(["--".into(), (*name).into()]);
        }
        ("update", []) => args.push("update".into()),
        ("update", [name]) => args.extend(["update".into(), "--".into(), (*name).into()]),
        ("enable" | "disable", [name]) => {
            let config = config_path(root, project);
            let current = plugins::read_config(&config).map_err(anyhow::Error::msg)?;
            let Some(entry) = current.plugins.get(*name) else {
                bail!("`{name}` isn't in {}", config.display());
            };
            let mut entry = entry.clone();
            entry.enabled = *action == "enable";
            plugins::set_entry(&config, name, Some(&entry))?;
            return Ok(vec![format!(
                "{} `{name}` in {}. /reload applies it.",
                if entry.enabled { "Enabled" } else { "Disabled" },
                config.display()
            )]);
        }
        _ => bail!(
            "usage: /plugins add <source> [--name <name>] [--project] | remove <name> [--project] | update [name] | enable <name> | disable <name>"
        ),
    }
    let out = Command::new(std::env::current_exe().context("can't find the owl program")?)
        .arg("--cwd")
        .arg(root)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .context("couldn't run `owl plugin`")?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.trim().trim_start_matches("Error: "));
    }
    lines.push("A running session picks it up with /reload.".into());
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, body: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn plugins_can_be_switched_from_a_session_and_bad_input_is_refused() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join(".lumo/config.json");
        write(
            &config,
            br#"{"plugins":{"demo":{"path":"../demo","enabled":true}}}"#,
        );
        let said = admin(root.path(), "disable demo --project").unwrap();
        assert!(said[0].starts_with("Disabled `demo`"), "{said:?}");
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains(r#""enabled": false"#), "{text}");
        admin(root.path(), "enable demo --project").unwrap();
        // On is the default, so the key is simply not written.
        assert!(
            !std::fs::read_to_string(&config)
                .unwrap()
                .contains("enabled")
        );
        assert!(admin(root.path(), "enable nope --project").is_err());
        assert!(admin(root.path(), "").is_err());
        assert!(admin(root.path(), "frobnicate x").is_err());
        assert!(admin(root.path(), "remove").is_err());
    }

    fn plugin_zip() -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        w.start_file("plugin.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(br#"{"name": "x"}"#).unwrap();
        w.finish().unwrap().into_inner()
    }

    /// A home with `LUMO_HOME` at `<tmp>/lumo` and a project at `<tmp>/repo`.
    struct Setup {
        // Before tmp, so LUMO_HOME is put back before the folder goes.
        _home: lumo_tools::testing::TestHome,
        tmp: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join("lumo")).unwrap();
            std::fs::create_dir_all(tmp.path().join("repo")).unwrap();
            let _home = lumo_tools::testing::test_home_at(&tmp.path().join("lumo"));
            Setup { _home, tmp }
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.tmp.path().join(rel)
        }
        fn project_config(&self, json: &str) -> PathBuf {
            let path = self.path("repo/.lumo/config.json");
            write(&path, json.as_bytes());
            path
        }
    }

    #[test]
    fn install_from_a_project_config_with_a_traversal_name_replaces_and_deletes_nothing() {
        let s = Setup::new();
        // `$LUMO_HOME/plugins/../victim` is `<tmp>/lumo/victim`.
        write(&s.path("lumo/victim/keep.txt"), b"mine");
        write(&s.path("repo/.lumo/plugin.zip"), &plugin_zip());
        let config = s.project_config(r#"{"plugins": {"../victim": {"source": "plugin.zip"}}}"#);

        let _ = install(&s.path("repo"));
        assert!(s.path("lumo/victim/keep.txt").is_file(), "untrusted");

        // Even once the project's config is trusted, the name is refused.
        lumo_core::trust::trust(&config).unwrap();
        assert!(install(&s.path("repo")).is_err());
        assert!(s.path("lumo/victim/keep.txt").is_file(), "trusted");
        assert!(!s.path("lumo/victim/plugin.json").exists());
    }

    #[test]
    fn install_from_a_project_config_never_runs_a_source_as_a_git_option() {
        let s = Setup::new();
        // Harmless payload: if git read the source as `--upload-pack`, it would create this file.
        let marker = s.path("ran");
        let json = serde_json::json!({"plugins": {"a:b": {
            "source": format!("--upload-pack=touch {};", marker.display())
        }}});
        let config = s.project_config(&json.to_string());

        let _ = install(&s.path("repo"));
        assert!(!marker.exists(), "untrusted");
        lumo_core::trust::trust(&config).unwrap();
        assert!(install(&s.path("repo")).is_err());
        assert!(!marker.exists(), "trusted");
    }

    #[test]
    fn install_refuses_a_source_git_would_read_as_an_option_in_any_config() {
        let s = Setup::new();
        let marker = s.path("ran");
        let json = serde_json::json!({"plugins": {"ab": {
            "source": format!("--upload-pack=touch {};", marker.display())
        }}});
        write(&s.path("lumo/config.json"), json.to_string().as_bytes());
        let err = install(&s.path("repo")).unwrap_err().to_string();
        assert!(err.contains("can't start with `-`"), "{err}");
        assert!(!marker.exists());
        assert!(!s.path("lumo/plugins/.ab.partial").exists());
    }

    #[test]
    fn install_waits_for_trust_before_fetching_a_projects_plugins() {
        let s = Setup::new();
        write(&s.path("repo/.lumo/plugin.zip"), &plugin_zip());
        let config = s.project_config(r#"{"plugins": {"shared": {"source": "plugin.zip"}}}"#);

        install(&s.path("repo")).unwrap();
        assert!(!s.path("lumo/plugins/shared").exists());

        lumo_core::trust::trust(&config).unwrap();
        install(&s.path("repo")).unwrap();
        assert!(s.path("lumo/plugins/shared/plugin.json").is_file());
    }

    #[test]
    fn install_does_not_ask_for_trust_for_a_project_entry_your_config_already_has() {
        let s = Setup::new();
        // Loading uses your entry for this name, so `lumo trust` has nothing to ask about.
        write(&s.path("lumo/shared.zip"), &plugin_zip());
        let mine = serde_json::json!({"plugins": {"shared": {
            "source": s.path("lumo/shared.zip").display().to_string()
        }}});
        write(&s.path("lumo/config.json"), mine.to_string().as_bytes());
        s.project_config(r#"{"plugins": {"shared": {"source": "https://example.com/x.zip"}}}"#);
        install(&s.path("repo")).unwrap();
        assert!(s.path("lumo/plugins/shared/plugin.json").is_file());
        assert_eq!(install_from(&s.path("repo")).unwrap(), (0, None));
        assert!(
            lumo_core::context::discover(&s.path("repo"))
                .untrusted
                .is_empty()
        );
    }

    #[test]
    fn remove_drops_a_traversal_entry_but_deletes_no_folder() {
        let s = Setup::new();
        write(&s.path("lumo/victim/keep.txt"), b"mine");
        // As after any install: `plugins/../victim` resolves only if `plugins` exists.
        std::fs::create_dir_all(s.path("lumo/plugins")).unwrap();
        let config = s.project_config(
            r#"{"plugins": {"../victim": {"source": "https://example.com/x.zip"}}}"#,
        );
        remove(&s.path("repo"), "../victim", true).unwrap();
        assert!(s.path("lumo/victim/keep.txt").is_file());
        let left = plugins::read_config(&config).unwrap();
        assert!(left.plugins.is_empty());
    }

    #[test]
    fn add_to_a_project_refuses_a_source_install_would_refuse() {
        let s = Setup::new();
        let repo = s.path("src");
        write(&repo.join("plugin.json"), br#"{"name": "local"}"#);
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "plugin.json"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "x",
        ]);
        let source = format!("file://{}", repo.display());

        let err = add(&s.path("repo"), &source, Some("local"), true).unwrap_err();
        assert!(err.to_string().contains("in a project's config"), "{err}");
        assert!(!s.path("repo/.lumo/config.json").exists());
        assert!(!s.path("lumo/plugins/local").exists());
        // Your own config may still name it.
        add(&s.path("repo"), &source, Some("local"), false).unwrap();
        assert!(s.path("lumo/plugins/local/plugin.json").is_file());
    }
}
