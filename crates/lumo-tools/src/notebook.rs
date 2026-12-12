//! Jupyter notebooks (`.ipynb`): `filesystem__fs_read` shows one as a list of cells, and
//! `filesystem__notebook_edit` replaces, inserts or deletes a cell. A notebook is JSON with the
//! outputs (often large pictures) beside the code, so editing it as text is error-prone and
//! reading it that way wastes most of the output. Owl addition.

use futures::FutureExt;
use futures::future::BoxFuture;
use lumo_llm::ToolSpec;
use serde_json::{Map, Value, json};

use crate::fs::{refuse_path, unified_diff};
use crate::path::{in_workspace, relative, resolve_write};
use crate::{Detail, Effect, FileChange, Tool, ToolContext, ToolOutput, sha256_hex, str_arg};

pub const NAME: &str = "filesystem__notebook_edit";
const MAX_OUTPUT_CHARS: usize = 600;
const MAX_NOTEBOOK_BYTES: u64 = 10 * 1024 * 1024;

fn source_of(cell: &Value) -> String {
    match cell.get("source") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// `source` as notebooks store it: a list of lines, each but the last ending in a newline.
fn lines_of(source: &str) -> Value {
    Value::Array(source.split_inclusive('\n').map(|l| json!(l)).collect())
}

fn kind_of(cell: &Value) -> &str {
    cell.get("cell_type")
        .and_then(Value::as_str)
        .unwrap_or("code")
}

fn short(text: &str) -> String {
    let t: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
    if text.chars().count() > MAX_OUTPUT_CHARS {
        format!("{t}…")
    } else {
        t
    }
}

/// What a code cell printed or returned, as text: pictures and other rich data are named, not shown.
fn outputs_of(cell: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for o in cell
        .get("outputs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match o.get("output_type").and_then(Value::as_str) {
            Some("stream") => out.push(format!(
                "stream: {}",
                short(&source_of(&json!({"source": o["text"].clone()})))
            )),
            Some("error") => out.push(format!(
                "error: {}: {}",
                o.get("ename").and_then(Value::as_str).unwrap_or(""),
                short(o.get("evalue").and_then(Value::as_str).unwrap_or(""))
            )),
            _ => {
                let data = o.get("data").and_then(Value::as_object);
                if let Some(text) = data.and_then(|d| d.get("text/plain")) {
                    out.push(format!(
                        "result: {}",
                        short(&source_of(&json!({"source": text.clone()})))
                    ));
                }
                for k in data.into_iter().flat_map(Map::keys) {
                    if k != "text/plain" {
                        out.push(format!("[{k} output left out]"));
                    }
                }
            }
        }
    }
    out
}

/// The notebook in `bytes` as numbered cells, for `filesystem__fs_read`. `None` unless `name` is
/// a `.ipynb`; `Some(Err)` if it isn't a notebook.
pub fn text(name: &str, bytes: &[u8]) -> Option<Result<String, String>> {
    if !name.to_ascii_lowercase().ends_with(".ipynb") {
        return None;
    }
    Some(parse(bytes).map(|nb| render(&nb)))
}

fn parse(bytes: &[u8]) -> Result<Value, String> {
    let nb: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("not a readable notebook: {e}"))?;
    if !nb.get("cells").is_some_and(Value::is_array) {
        return Err("not a notebook: no `cells` list".into());
    }
    if nb.get("nbformat").and_then(Value::as_u64).unwrap_or(0) < 4 {
        return Err("only notebooks in format 4 or newer are supported".into());
    }
    Ok(nb)
}

fn render(nb: &Value) -> String {
    let cells = nb["cells"].as_array().map_or(&[][..], Vec::as_slice);
    let lang = nb["metadata"]["kernelspec"]["language"]
        .as_str()
        .unwrap_or("?");
    let mut s = format!("Notebook: {} cells · {lang}\n", cells.len());
    for (i, c) in cells.iter().enumerate() {
        let id = c
            .get("id")
            .and_then(Value::as_str)
            .map(|i| format!(" · id {i}"))
            .unwrap_or_default();
        s.push_str(&format!(
            "\n[cell {i} · {}{id}]\n{}\n",
            kind_of(c),
            source_of(c).trim_end()
        ));
        for o in outputs_of(c) {
            s.push_str(&format!("  → {}\n", o.trim_end().replace('\n', "\n    ")));
        }
    }
    s
}

/// A new id for a cell, for notebooks that give cells ids (format 4.5).
fn new_id(nb: &Value) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let taken: Vec<&str> = nb["cells"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("id").and_then(Value::as_str))
        .collect();
    let mut n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    loop {
        n = n
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let id = format!("{:08x}", (n >> 24) as u32);
        if !taken.contains(&id.as_str()) {
            return id;
        }
    }
}

fn blank_cell(nb: &Value, kind: &str, source: &str) -> Value {
    let mut cell = Map::new();
    cell.insert("cell_type".into(), json!(kind));
    cell.insert("metadata".into(), json!({}));
    cell.insert("source".into(), lines_of(source));
    if kind == "code" {
        cell.insert("execution_count".into(), Value::Null);
        cell.insert("outputs".into(), json!([]));
    }
    let minor = nb
        .get("nbformat_minor")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if nb["nbformat"].as_u64() == Some(4) && minor >= 5 {
        cell.insert("id".into(), json!(new_id(nb)));
    }
    Value::Object(cell)
}

/// Jupyter's own layout: keys sorted, one space of indent, a newline at the end.
fn serialise(nb: &Value) -> Result<Vec<u8>, String> {
    use serde::Serialize;
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
    nb.serialize(&mut ser).map_err(|e| e.to_string())?;
    out.push(b'\n');
    Ok(out)
}

struct Change {
    notebook: Value,
    said: String,
}

fn apply(nb: &Value, args: &Value) -> Result<Change, String> {
    let mut nb = nb.clone();
    let action = str_arg(args, "action")?;
    let len = nb["cells"].as_array().map_or(0, Vec::len);
    let at = match args.get("cell") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or("`cell` is a number: the cell's index")? as usize),
    };
    let kind = args.get("cell_type").and_then(Value::as_str);
    if let Some(k) = kind
        && !matches!(k, "code" | "markdown")
    {
        return Err("`cell_type` is code or markdown".into());
    }
    let cells = nb["cells"].as_array_mut().expect("checked when parsed");
    let said = match action {
        "replace" | "delete" => {
            let i = at.ok_or("`cell`: say which cell")?;
            if i >= len {
                return Err(format!("no cell {i}: the notebook has {len}"));
            }
            if action == "delete" {
                cells.remove(i);
                format!("Deleted cell {i}")
            } else {
                let source = str_arg(args, "source")?;
                let old_kind = kind_of(&cells[i]).to_string();
                let new_kind = kind.unwrap_or(&old_kind).to_string();
                let cell = &mut cells[i];
                cell["source"] = lines_of(source);
                if new_kind != old_kind {
                    cell["cell_type"] = json!(new_kind);
                }
                match new_kind.as_str() {
                    // What the old code printed no longer describes the new code.
                    "code" => {
                        cell["outputs"] = json!([]);
                        cell["execution_count"] = Value::Null;
                    }
                    _ => {
                        let c = cell.as_object_mut().expect("a cell is an object");
                        c.remove("outputs");
                        c.remove("execution_count");
                    }
                }
                format!("Replaced cell {i}")
            }
        }
        "insert" => {
            let i = at.unwrap_or(len);
            if i > len {
                return Err(format!("can't insert at {i}: the notebook has {len} cells"));
            }
            let source = str_arg(args, "source")?;
            let new = blank_cell(&nb, kind.unwrap_or("code"), source);
            nb["cells"].as_array_mut().expect("checked").insert(i, new);
            format!("Inserted a {} cell at {i}", kind.unwrap_or("code"))
        }
        other => {
            return Err(format!(
                "`action` is replace, insert or delete, not `{other}`"
            ));
        }
    };
    Ok(Change { notebook: nb, said })
}

pub struct NotebookEdit;

impl Tool for NotebookEdit {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Change one cell of a Jupyter notebook (.ipynb): `action` replace (new \
                `source` for cell `cell`), insert (a new cell with `source` at index `cell`, or at \
                the end if `cell` is left out) or delete. Cells are numbered from 0 as \
                filesystem__fs_read shows them. `cell_type` is code or markdown. Replacing a code \
                cell clears its old outputs. Use this, not fs_edit, for notebooks."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The notebook, relative to the workspace root" },
                    "action": { "type": "string", "enum": ["replace", "insert", "delete"] },
                    "cell": { "type": "integer", "minimum": 0, "description": "Index of the cell (for insert: where the new one goes)" },
                    "source": { "type": "string", "description": "The cell's new text (replace, insert)" },
                    "cell_type": { "type": "string", "enum": ["code", "markdown"] }
                },
                "required": ["path", "action"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Write
    }

    fn title(&self, args: &Value) -> String {
        let path = args.get("path").and_then(Value::as_str).unwrap_or("?");
        let action = args.get("action").and_then(Value::as_str).unwrap_or("edit");
        match args.get("cell").and_then(Value::as_u64) {
            Some(c) => format!("{action} cell {c} of {path}"),
            None => format!("{action} a cell of {path}"),
        }
    }

    fn refuse(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        if !args
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|p| p.to_ascii_lowercase().ends_with(".ipynb"))
        {
            return Some(
                "this edits notebooks (.ipynb); use filesystem__fs_edit for other files".into(),
            );
        }
        refuse_path(args, ctx)
    }

    fn preview(&self, args: &Value, ctx: &ToolContext) -> Option<Detail> {
        let path = resolve_write(&ctx.root, str_arg(args, "path").ok()?).ok()?;
        let nb = parse(&std::fs::read(&path).ok()?).ok()?;
        let change = apply(&nb, args).ok()?;
        let (diff, ..) = unified_diff(
            &relative(&ctx.root, &path),
            &render(&nb),
            &render(&change.notebook),
        );
        Some(Detail::Diff(diff))
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move { edit(&args, ctx).unwrap_or_else(ToolOutput::error) }.boxed()
    }
}

fn edit(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let path = resolve_write(&ctx.root, str_arg(args, "path")?)?;
    let rel = relative(&ctx.root, &path);
    if std::fs::metadata(&path)
        .map_err(|e| format!("{rel}: {e}"))?
        .len()
        > MAX_NOTEBOOK_BYTES
    {
        return Err(format!("{rel} is too large to edit here"));
    }
    let before = std::fs::read(&path).map_err(|e| format!("{rel}: {e}"))?;
    let nb = parse(&before).map_err(|e| format!("{rel}: {e}"))?;
    let change = apply(&nb, args)?;
    let after = serialise(&change.notebook)?;
    crate::path::write_nofollow(&path, &after).map_err(|e| format!("{rel}: {e}"))?;
    let (diff, adds, dels) = unified_diff(&rel, &render(&nb), &render(&change.notebook));
    let mut out = ToolOutput::ok(
        format!("{} in {rel}", change.said),
        format!("+{adds} −{dels}"),
    )
    .with_detail(Detail::Diff(diff));
    if in_workspace(&ctx.root, &path) {
        out.files.push(FileChange {
            path: rel,
            before: Some(sha256_hex(&before)),
            after: Some(sha256_hex(&after)),
            original: Some(std::sync::Arc::new(before)),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NB: &str = r##"{"cells":[
      {"cell_type":"markdown","id":"aaaaaaaa","metadata":{},"source":["# Title"]},
      {"cell_type":"code","id":"bbbbbbbb","metadata":{},"execution_count":3,"outputs":[
        {"output_type":"stream","name":"stdout","text":["hi\n"]},
        {"output_type":"display_data","data":{"image/png":"AAAA","text/plain":["<Figure>"]},"metadata":{}}],
       "source":["print('hi')\n","x = 1"]}],
      "metadata":{"kernelspec":{"language":"python","name":"python3"}},"nbformat":4,"nbformat_minor":5}"##;

    #[test]
    fn a_notebook_reads_as_cells_without_the_pictures() {
        let text = text("a.ipynb", NB.as_bytes()).unwrap().unwrap();
        assert!(text.contains("Notebook: 2 cells · python"), "{text}");
        assert!(text.contains("[cell 1 · code · id bbbbbbbb]"), "{text}");
        assert!(text.contains("→ stream: hi"), "{text}");
        assert!(text.contains("result: <Figure>") && text.contains("[image/png output left out]"));
        assert!(!text.contains("AAAA"));
        assert!(super::text("a.txt", b"x").is_none());
        assert!(super::text("a.ipynb", b"{}").unwrap().is_err());
    }

    #[test]
    fn cells_are_replaced_inserted_and_deleted() {
        let nb = parse(NB.as_bytes()).unwrap();
        let c = apply(
            &nb,
            &json!({"action":"replace","cell":1,"source":"y = 2\nprint(y)"}),
        )
        .unwrap();
        let cell = &c.notebook["cells"][1];
        assert_eq!(cell["source"], json!(["y = 2\n", "print(y)"]));
        assert_eq!(cell["outputs"], json!([]));
        assert_eq!(cell["execution_count"], Value::Null);
        assert_eq!(cell["id"], "bbbbbbbb");

        let c = apply(
            &nb,
            &json!({"action":"insert","cell":1,"source":"## Next","cell_type":"markdown"}),
        )
        .unwrap();
        let cells = c.notebook["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[1]["cell_type"], "markdown");
        assert!(cells[1].get("outputs").is_none());
        assert_eq!(cells[1]["id"].as_str().unwrap().len(), 8);
        let c = apply(&nb, &json!({"action":"insert","source":"z"})).unwrap();
        assert_eq!(c.notebook["cells"][2]["cell_type"], "code");

        let c = apply(&nb, &json!({"action":"delete","cell":0})).unwrap();
        assert_eq!(c.notebook["cells"].as_array().unwrap().len(), 1);
        assert!(apply(&nb, &json!({"action":"delete","cell":5})).is_err());
        assert!(apply(&nb, &json!({"action":"insert","cell":9,"source":"x"})).is_err());
        assert!(apply(&nb, &json!({"action":"replace","cell":0})).is_err());
        assert!(apply(&nb, &json!({"action":"smash","cell":0})).is_err());
    }

    #[test]
    fn it_writes_the_file_the_way_jupyter_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.ipynb"), NB).unwrap();
        let ctx = ToolContext {
            root: root.clone(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        let out = edit(
            &json!({"path":"a.ipynb","action":"replace","cell":0,"source":"# New"}),
            &ctx,
        )
        .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let written = std::fs::read_to_string(root.join("a.ipynb")).unwrap();
        assert!(written.ends_with("}\n"));
        assert!(written.contains("\n \"cells\": ["), "{written}");
        assert!(written.contains("# New"));
        assert_eq!(out.files.len(), 1);
        assert!(
            NotebookEdit
                .refuse(&json!({"path":"a.txt","action":"delete"}), &ctx)
                .is_some()
        );
    }
}
