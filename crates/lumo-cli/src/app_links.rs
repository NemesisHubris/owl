//! Opening app links such as `proton-lumo://oauth/callback`, which the Lumo AI Slack app sends
//! its sign-ins back to. While `lumo mcp login` waits, Lumo Code is made the app the system
//! opens the scheme with, and the one that was is put back afterwards:
//!
//! - macOS: Lumo Code.app, which passes on the links Lumo Code waits for and gives Lumo Desktop
//!   the rest.
//! - Linux: a `.desktop` entry running `lumo oauth-callback <link>`, set with `xdg-mime`.
//! - Windows: the scheme's `shell\open\command` under `HKCU\Software\Classes`.

use anyhow::{Result, bail};

/// The `lumo_mcp::oauth::ClaimScheme` for this system.
pub fn claim(scheme: &str) -> Result<Box<dyn Send>, String> {
    imp::claim(scheme)
}

/// `lumo oauth-callback <link>`: what the system runs to open one on Linux and Windows.
pub async fn open(link: &str) -> Result<()> {
    if !lumo_mcp::app_link::forward(link)
        .await
        .map_err(anyhow::Error::msg)?
    {
        bail!("no sign-in in Lumo Code is waiting for this link; run `owl mcp login` again");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod imp {
    use crate::desktop::{BUNDLE_ID, EXECUTABLE, SCHEMES};
    use std::path::PathBuf;
    use std::process::Command;

    pub fn claim(scheme: &str) -> Result<Box<dyn Send>, String> {
        if !SCHEMES.contains(&scheme) {
            return Err(format!(
                "on macOS it only opens {}:// links",
                SCHEMES.join(":// and ")
            ));
        }
        let app = crate::desktop::app().map_err(|e| format!("{e:#}"))?;
        let exe = app.join("Contents/MacOS").join(EXECUTABLE);
        let out = Command::new(&exe)
            .args(["claim", scheme])
            .output()
            .map_err(|e| format!("couldn't run Lumo Code.app: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(Box::new(Restore {
            exe,
            scheme: scheme.to_string(),
            before: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        }))
    }

    struct Restore {
        exe: PathBuf,
        scheme: String,
        before: String,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            if !self.before.is_empty() && !self.before.eq_ignore_ascii_case(BUNDLE_ID) {
                let _ = Command::new(&self.exe)
                    .args(["restore", &self.scheme, &self.before])
                    .output();
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::process::Command;

    const ENTRY: &str = "lumo-code-links.desktop";

    pub fn claim(scheme: &str) -> Result<Box<dyn Send>, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let apps = dirs::data_dir()
            .ok_or("there's no data directory to add Lumo Code's entry to")?
            .join("applications");
        let mime = format!("x-scheme-handler/{scheme}");
        std::fs::create_dir_all(&apps)
            .and_then(|()| std::fs::write(apps.join(ENTRY), entry(&exe.to_string_lossy(), &mime)))
            .map_err(|e| format!("couldn't write {}: {e}", apps.join(ENTRY).display()))?;
        let before = xdg_mime(&["query", "default", &mime]).unwrap_or_default();
        xdg_mime(&["default", ENTRY, &mime])?;
        Ok(Box::new(Restore { mime, before }))
    }

    /// A desktop entry quotes its command's arguments, escaping `"`, `` ` ``, `$` and `\`.
    fn entry(exe: &str, mime: &str) -> String {
        let mut quoted = String::new();
        for c in exe.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        format!(
            "[Desktop Entry]\nType=Application\nName=Lumo Code\nNoDisplay=true\n\
             Exec=\"{quoted}\" oauth-callback %u\nMimeType={mime};\n"
        )
    }

    fn xdg_mime(args: &[&str]) -> Result<String, String> {
        let out = Command::new("xdg-mime")
            .args(args)
            .output()
            .map_err(|e| format!("couldn't run xdg-mime ({e}); install xdg-utils"))?;
        if !out.status.success() {
            return Err(format!(
                "xdg-mime {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    struct Restore {
        mime: String,
        before: String,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            if !self.before.is_empty() && self.before != ENTRY {
                let _ = xdg_mime(&["default", &self.before, &self.mime]);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_entry_quotes_the_program() {
            let e = super::entry("/opt/my \"lumo\"/lumo", "x-scheme-handler/proton-lumo");
            assert!(
                e.contains("Exec=\"/opt/my \\\"lumo\\\"/lumo\" oauth-callback %u\n"),
                "{e}"
            );
            assert!(e.contains("MimeType=x-scheme-handler/proton-lumo;\n"));
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::process::Command;

    pub fn claim(scheme: &str) -> Result<Box<dyn Send>, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let key = format!(r"HKCU\Software\Classes\{scheme}");
        let command = format!(r"{key}\shell\open\command");
        let before = default_value(&command);
        let had_key = reg(&["query", &key]).is_ok();
        reg(&["add", &key, "/ve", "/d", &format!("URL:{scheme}"), "/f"])?;
        reg(&["add", &key, "/v", "URL Protocol", "/d", "", "/f"])?;
        let open = format!("\"{}\" oauth-callback \"%1\"", exe.display());
        reg(&["add", &command, "/ve", "/d", &open, "/f"])?;
        Ok(Box::new(Restore {
            key,
            command,
            before,
            had_key,
        }))
    }

    fn reg(args: &[&str]) -> Result<String, String> {
        let out = Command::new("reg")
            .args(args)
            .output()
            .map_err(|e| format!("couldn't run reg: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "reg {} failed: {}",
                args[0],
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// A key's default value, from `reg query <key> /ve`.
    fn default_value(key: &str) -> Option<String> {
        let out = reg(&["query", key, "/ve"]).ok()?;
        out.lines()
            .find_map(|l| {
                l.split_once("REG_SZ")
                    .or_else(|| l.split_once("REG_EXPAND_SZ"))
            })
            .map(|(_, v)| v.trim().to_string())
    }

    struct Restore {
        key: String,
        command: String,
        before: Option<String>,
        had_key: bool,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = match (&self.before, self.had_key) {
                (Some(b), _) => reg(&["add", &self.command, "/ve", "/d", b, "/f"]),
                (None, false) => reg(&["delete", &self.key, "/f"]),
                (None, true) => Ok(String::new()),
            };
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod imp {
    pub fn claim(_: &str) -> Result<Box<dyn Send>, String> {
        Err("Lumo Code can't open app links on this system".into())
    }
}
