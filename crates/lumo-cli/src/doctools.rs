//! `/doctools`: what Owl can use to read and make PDF, Word, Excel and PowerPoint files, and an
//! optional install of a private Python environment for the rest. Owl addition.
//!
//! Nothing here runs unless the user types the command, and nothing is installed without a second,
//! explicit `yes`. The environment lives in `<Owl data folder>/tools/docs/venv`, never in the system
//! Python, and `/doctools remove yes` deletes exactly that folder.

use std::path::{Path, PathBuf};
use std::process::Command as Process;

use lumo_tui::commands::{Command, Commands, Out, Running};

/// Exact versions, checked on PyPI on 2026-12-10. Installed from binary wheels only, so no package
/// runs build code on this machine.
pub(crate) const CORE: &[&str] = &[
    "pypdf==7.3.1",
    "pdfplumber==0.11.11",
    "python-docx==1.2.0",
    "python-pptx==1.0.2",
    "openpyxl==3.1.5",
    "reportlab==5.1.3",
    "defusedxml==0.7.1",
    "pdf2image==1.17.1",
];
/// Optional: one command that turns most documents into Markdown. Pulls in pandas and an ONNX
/// runtime, which is most of its size.
pub(crate) const FULL: &str = "markitdown[pdf,docx,pptx,xlsx]==0.1.10";

const SYSTEM_TOOLS: &[(&str, &str)] = &[
    ("pdftotext", "PDF text"),
    ("pdftoppm", "PDF pages as images"),
    ("pdfinfo", "PDF details"),
    ("tesseract", "OCR for scans"),
    ("pandoc", "Word and Markdown conversion"),
    ("soffice", "LibreOffice: render and convert Office files"),
    ("qpdf", "PDF merge and split"),
];

pub(crate) struct WithDocTools<C> {
    inner: C,
    home: PathBuf,
    list: Vec<Command>,
}

impl<C: Commands> WithDocTools<C> {
    pub(crate) fn new(inner: C, home: PathBuf) -> Self {
        let mut list: Vec<Command> = inner
            .list()
            .iter()
            .map(|c| Command {
                name: c.name,
                args: c.args,
                help: c.help,
            })
            .collect();
        list.push(Command {
            name: "/doctools",
            args: "[install [full] | remove]",
            help: "PDF, Word, Excel and PowerPoint: what is available, and an optional private install",
        });
        Self { inner, home, list }
    }
}

impl<C: Commands> Commands for WithDocTools<C> {
    fn list(&self) -> &[Command] {
        &self.list
    }
    fn run(&self, name: &str, arg: &str) -> Option<Running> {
        if name != "/doctools" {
            return self.inner.run(name, arg);
        }
        let (home, arg) = (self.home.clone(), arg.to_string());
        Some(Box::pin(async move {
            let lines = tokio::task::spawn_blocking(move || handle(&home, &arg))
                .await
                .map_err(|e| e.to_string())??;
            Ok(lines.into_iter().map(Out::Text).collect())
        }))
    }
    fn run_streaming(
        &self,
        name: &str,
        arg: &str,
        send: tokio::sync::mpsc::UnboundedSender<lumo_tui::commands::Output>,
    ) -> bool {
        self.inner.run_streaming(name, arg, send)
    }
    fn save_model(&self, model: &str) -> Result<(), String> {
        self.inner.save_model(model)
    }
    fn save_preference(&self, key: &str, value: &str) -> Result<(), String> {
        self.inner.save_preference(key, value)
    }
    fn command_usage(&self) -> Vec<(String, u32)> {
        self.inner.command_usage()
    }
    fn save_command_usage(&self, counts: &[(String, u32)]) {
        self.inner.save_command_usage(counts)
    }
    fn connectors(&self) -> Option<std::sync::Arc<dyn lumo_tui::connectors::Connectors>> {
        self.inner.connectors()
    }
}

/// `doctools__setup`: the model asks for the private install. It is an Execute tool, so the
/// user sees the plan (what, where, how big) as a normal approval prompt and nothing is
/// installed without a yes; `/doctools install` stays the same by hand.
pub(crate) struct Setup {
    pub(crate) home: PathBuf,
}

impl Setup {
    fn full(args: &serde_json::Value) -> bool {
        args.get("full").and_then(serde_json::Value::as_bool) == Some(true)
    }
}

impl lumo_tools::Tool for Setup {
    fn spec(&self) -> lumo_llm::ToolSpec {
        lumo_llm::ToolSpec {
            name: "doctools__setup".into(),
            description: format!(
                "Install the Python libraries the pdf, docx, xlsx and pptx skills use (pypdf, \
                 python-docx, openpyxl, python-pptx and others) into a private folder, plus the \
                 skills' helper scripts. The user is asked first and sees what is installed, where \
                 and how big. Call it only when a document task needs a library that `{}` \
                 does not have, never as a first step: reading Word, Excel and PowerPoint files \
                 needs nothing installed. `full` adds markitdown (about 390 MB in all instead of 110).",
                venv_python(&self.home).display()
            ),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "full": { "type": "boolean", "description": "Also install markitdown" }
                }
            }),
        }
    }

    fn effect(&self) -> lumo_tools::Effect {
        lumo_tools::Effect::Execute
    }

    fn title(&self, args: &serde_json::Value) -> String {
        let full = Self::full(args);
        format!(
            "install document libraries into {} (about {} MB from PyPI, exact versions, binary wheels only)",
            base(&self.home).join("venv").display(),
            if full { 390 } else { 110 }
        )
    }

    fn run<'a>(
        &'a self,
        args: serde_json::Value,
        _ctx: &'a lumo_tools::ToolContext,
    ) -> futures::future::BoxFuture<'a, lumo_tools::ToolOutput> {
        Box::pin(async move {
            let (home, full) = (self.home.clone(), Self::full(&args));
            match tokio::task::spawn_blocking(move || install(&home, full, true)).await {
                Ok(Ok(lines)) => lumo_tools::ToolOutput::ok(lines.join("\n"), "installed"),
                Ok(Err(e)) => lumo_tools::ToolOutput::error(e),
                Err(e) => lumo_tools::ToolOutput::error(e.to_string()),
            }
        })
    }
}

/// Write the helper scripts (validate, comments, tracked changes, recalculation, form filling,
/// LibreOffice wrapper) where the skills expect them. They are embedded in the binary; see
/// `lumo_core::doc_scripts`. Returns how many files were written.
pub(crate) fn write_scripts(home: &Path) -> Result<usize, String> {
    use lumo_core::doc_scripts as d;
    let root = base(home).join("skills");
    let mut n = 0;
    let mut put = |rel: &str, bytes: &[u8]| -> Result<(), String> {
        debug_assert!(!rel.contains("..") && !rel.starts_with('/'));
        let path = root.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        n += 1;
        Ok(())
    };
    for skill in ["docx", "xlsx", "pptx"] {
        for (f, b) in d::OFFICE {
            put(&format!("{skill}/scripts/office/{f}"), b)?;
        }
    }
    for (skill, files) in [
        ("docx", d::DOCX),
        ("xlsx", d::XLSX),
        ("pptx", d::PPTX),
        ("pdf", d::PDF),
    ] {
        for (f, b) in files {
            put(&format!("{skill}/scripts/{f}"), b)?;
        }
    }
    put("LICENSE-Apache-2.0.txt", d::LICENSE)?;
    Ok(n)
}

fn scripts_installed(home: &Path) -> bool {
    base(home)
        .join("skills/docx/scripts/office/validate.py")
        .is_file()
}

fn base(home: &Path) -> PathBuf {
    home.join("tools").join("docs")
}

fn venv_python(home: &Path) -> PathBuf {
    let v = base(home).join("venv");
    if cfg!(windows) {
        v.join("Scripts").join("python.exe")
    } else {
        v.join("bin").join("python")
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd"]
    } else {
        &[""]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|d| exts.iter().map(move |e| d.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

fn python3() -> Option<PathBuf> {
    on_path("python3").or_else(|| on_path("python"))
}

fn folder_mb(dir: &Path) -> u64 {
    fn walk(dir: &Path) -> u64 {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| match e.metadata() {
                Ok(m) if m.is_dir() => walk(&e.path()),
                Ok(m) => m.len(),
                Err(_) => 0,
            })
            .sum()
    }
    walk(dir) / 1_000_000
}

fn handle(home: &Path, arg: &str) -> Result<Vec<String>, String> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    let yes = words.last() == Some(&"yes");
    let words: Vec<&str> = words.into_iter().filter(|w| *w != "yes").collect();
    match words.as_slice() {
        [] | ["status"] => Ok(status(home)),
        ["install"] => install(home, false, yes),
        ["install", "full"] => install(home, true, yes),
        ["remove"] => remove(home, yes),
        _ => Err("use /doctools, /doctools install [full], or /doctools remove".into()),
    }
}

pub(crate) fn status(home: &Path) -> Vec<String> {
    let mut out = vec![
        "Documents: PDF, Word, Excel, PowerPoint".to_string(),
        String::new(),
    ];
    match python3() {
        Some(p) => out.push(format!("  python3        found ({})", p.display())),
        None => out.push(
            "  python3        not found: only the PDF command-line tools below can work".into(),
        ),
    }
    for (tool, what) in SYSTEM_TOOLS {
        let at = on_path(tool).map_or("not found".to_string(), |p| p.display().to_string());
        out.push(format!("  {tool:<14} {at}   ({what})"));
    }
    let py = venv_python(home);
    if py.is_file() {
        out.push(format!(
            "  private venv   installed, {} MB, {}",
            folder_mb(&base(home)),
            base(home).join("venv").display()
        ));
    } else {
        out.push("  private venv   not installed".to_string());
    }
    out.push(format!(
        "  helper scripts {}",
        if scripts_installed(home) {
            format!("installed in {}", base(home).join("skills").display())
        } else {
            "not installed (validate, tracked changes, comments, recalculation, form filling)"
                .into()
        }
    ));
    out.push(String::new());
    out.push(
        "Owl's pdf, docx, xlsx and pptx skills use whatever is found, best first. Without anything \
         installed they can still read Word, Excel and PowerPoint text; PDFs need pdftotext."
            .into(),
    );
    if !py.is_file() {
        out.push(
            "/doctools install shows what the private install would add (about 110 MB, nothing system-wide)."
                .into(),
        );
    }
    out
}

fn install(home: &Path, full: bool, yes: bool) -> Result<Vec<String>, String> {
    let dir = base(home).join("venv");
    let mut packages: Vec<&str> = CORE.to_vec();
    if full {
        packages.push(FULL);
    }
    if !yes {
        return Ok(vec![
            "This would install the Python libraries Owl's document skills use, into a private folder:".into(),
            format!("  where    {}", dir.display()),
            format!("  what     {}", packages.join(", ")),
            "  plus     the helper scripts from anthropics/skills (Apache License 2.0) that ship inside Owl: validate, tracked changes, comments, recalculation, form filling".into(),
            format!(
                "  size     about {} MB{}",
                if full { 390 } else { 110 },
                if full { " (markitdown brings pandas and an ONNX runtime)" } else { "" }
            ),
            "  from     PyPI over the network, exact versions, binary wheels only (no package runs build code)".into(),
            "  not      system Python, sudo, or anything outside that folder".into(),
            "  undo     /doctools remove yes".into(),
            String::new(),
            format!("To go ahead type: /doctools install{} yes", if full { " full" } else { "" }),
            "LibreOffice and pandoc are system programs: install those with your package manager if you want page rendering.".into(),
        ]);
    }
    let Some(python) = python3() else {
        return Err(
            "python3 was not found on PATH, so there is nothing to build the environment with"
                .into(),
        );
    };
    std::fs::create_dir_all(base(home)).map_err(|e| e.to_string())?;
    let made = Process::new(&python)
        .args(["-m", "venv"])
        .arg(&dir)
        .output()
        .map_err(|e| format!("could not run {}: {e}", python.display()))?;
    if !made.status.success() {
        return Err(format!(
            "creating the environment failed: {}",
            tail(&made.stderr)
        ));
    }
    let done = Process::new(venv_python(home))
        .args([
            "-m",
            "pip",
            "install",
            "--only-binary=:all:",
            "--no-input",
            "--disable-pip-version-check",
        ])
        .args(&packages)
        .output()
        .map_err(|e| e.to_string())?;
    if !done.status.success() {
        return Err(format!(
            "installing failed (the half-built folder is still there; /doctools remove yes clears it): {}",
            tail(&done.stderr)
        ));
    }
    let scripts = write_scripts(home)?;
    let mut out = vec![format!(
        "Installed {} packages and {scripts} helper scripts ({} MB) in {}",
        packages.len(),
        folder_mb(&base(home)),
        dir.display()
    )];
    out.push("The pdf, docx, xlsx and pptx skills will use it from now on.".into());
    Ok(out)
}

fn remove(home: &Path, yes: bool) -> Result<Vec<String>, String> {
    let dir = base(home);
    if !dir.exists() {
        return Ok(vec!["Nothing to remove.".into()]);
    }
    // Only ever the folder this command made: it must be exactly <home>/tools/docs and not a link.
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !dir.ends_with("tools/docs") {
        return Err(format!(
            "{} is not a folder /doctools made; not touching it",
            dir.display()
        ));
    }
    if !yes {
        return Ok(vec![
            format!(
                "This deletes {} ({} MB) and nothing else.",
                dir.display(),
                folder_mb(&dir)
            ),
            "To go ahead type: /doctools remove yes".into(),
        ]);
    }
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(vec![format!("Removed {}", dir.display())])
}

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(6)..].join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_installed_or_deleted_without_a_yes() {
        let home = tempfile::tempdir().unwrap();
        let plan = handle(home.path(), "install").unwrap().join("\n");
        assert!(
            plan.contains("/doctools install yes") && plan.contains("binary wheels only"),
            "{plan}"
        );
        assert!(!base(home.path()).exists());
        std::fs::create_dir_all(base(home.path()).join("venv")).unwrap();
        let ask = handle(home.path(), "remove").unwrap().join("\n");
        assert!(
            ask.contains("remove yes") && base(home.path()).exists(),
            "{ask}"
        );
        handle(home.path(), "remove yes").unwrap();
        assert!(!base(home.path()).exists());
        assert!(handle(home.path(), "bogus").is_err());
    }

    #[test]
    fn status_names_every_tool_and_the_private_environment() {
        let home = tempfile::tempdir().unwrap();
        let s = status(home.path()).join("\n");
        for (tool, _) in SYSTEM_TOOLS {
            assert!(s.contains(tool), "{tool}: {s}");
        }
        assert!(s.contains("not installed"), "{s}");
    }

    #[test]
    fn the_helper_scripts_are_written_where_the_skills_look_for_them() {
        let home = tempfile::tempdir().unwrap();
        let n = write_scripts(home.path()).unwrap();
        assert!(n > 60, "{n}");
        let skills = base(home.path()).join("skills");
        for rel in [
            "docx/scripts/office/validate.py",
            "docx/scripts/office/soffice.py",
            "docx/scripts/comment.py",
            "docx/scripts/accept_changes.py",
            "docx/scripts/templates/comments.xml",
            "xlsx/scripts/recalc.py",
            "xlsx/scripts/office/soffice.py",
            "pptx/scripts/slide_text.py",
            "pptx/scripts/office/validate.py",
            "pdf/scripts/fill_fillable_fields.py",
            "LICENSE-Apache-2.0.txt",
        ] {
            assert!(skills.join(rel).is_file(), "{rel}");
        }
        // Owl's changed wrapper, not upstream's: no preload shim.
        let soffice =
            std::fs::read_to_string(skills.join("docx/scripts/office/soffice.py")).unwrap();
        assert!(!soffice.contains("gcc") && soffice.contains("Changes made for Owl"));
        assert!(scripts_installed(home.path()));
        // Running it again overwrites in place and adds nothing.
        assert_eq!(write_scripts(home.path()).unwrap(), n);
    }

    #[test]
    fn every_pinned_package_is_an_exact_version() {
        for p in CORE.iter().chain([&FULL]) {
            assert!(p.contains("=="), "{p}");
        }
    }
}
