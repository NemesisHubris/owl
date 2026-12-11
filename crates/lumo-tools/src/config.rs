//! Changing `$LUMO_HOME/config.json`, which holds the model, provider, theme, plugins and other
//! settings side by side.

use std::io::Write;
use std::path::Path;

use serde_json::{Map, Value};

/// Apply `change` to the object in `home/config.json` (an empty one if there's no file), keeping
/// everything else in it. A file that isn't a JSON object is left as it is.
pub fn edit(home: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    edit_file(&home.join("config.json"), change)
}

/// [`edit`] for any JSON object file, such as `mcp.json`. Written private to the user (0600) by
/// way of the temporary file it is replaced from.
pub fn edit_file(path: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let home = path.parent().unwrap_or(Path::new("."));
    let path = path.to_path_buf();
    let mut value: Value = match std::fs::read(&path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
        Err(e) => return Err(format!("couldn't read {}: {e}", path.display())),
    };
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must be a JSON object", path.display()))?;
    change(object);
    let save = || -> std::io::Result<()> {
        std::fs::create_dir_all(home)?;
        // Replace atomically so an interrupted write cannot truncate the user's other settings.
        let mut temp = tempfile::NamedTempFile::new_in(home)?;
        serde_json::to_writer_pretty(&mut temp, &value)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;
        Ok(())
    };
    save().map_err(|e| format!("couldn't save {}: {e}", path.display()))
}
