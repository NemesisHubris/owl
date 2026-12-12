//! The models the privacy guard can use, and fetching them.
//!
//! Each catalogue entry is pinned to a Hugging Face commit and every file to a SHA-256, so what
//! runs is exactly what was reviewed, whatever the repository says later. Nothing is fetched
//! unless the user asks (`lumo privacy download-model`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt;
use sha2::{Digest, Sha256};

pub struct ModelFile {
    /// Path in the repository.
    pub remote: &'static str,
    /// Name in the model's directory. The recognizer expects `model.onnx`, `tokenizer.json`
    /// and `config.json`.
    pub local: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

pub struct ModelSpec {
    pub name: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub license: &'static str,
    pub description: &'static str,
    pub files: &'static [ModelFile],
}

pub const DEFAULT_MODEL: &str = "bert-base-ner";

pub const CATALOGUE: &[ModelSpec] = &[ModelSpec {
    name: "bert-base-ner",
    repo: "Xenova/bert-base-NER",
    revision: "8e892123e8b7c2c0c2bd1dcb598b7d244c4e53aa",
    license: "MIT",
    description: "BERT-base token classifier (CoNLL-2003): people, organisations, places. \
                  English, 8-bit quantised.",
    files: &[
        ModelFile {
            remote: "onnx/model_quantized.onnx",
            local: "model.onnx",
            sha256: "caaee70a5518ec7f9e46e5308fcc9263a8c227703a9ce46cf61c69a552349648",
            size: 108_952_255,
        },
        ModelFile {
            remote: "tokenizer.json",
            local: "tokenizer.json",
            sha256: "343989712a36cd8b253efeaf8baf6a08b9d2583f78e395e83832e8ee9f8d8ee1",
            size: 668_923,
        },
        ModelFile {
            remote: "config.json",
            local: "config.json",
            sha256: "a73a2eccc921bbdea95a94b49a157d3694b5c2abbae7a6f3000e14404a9c31a8",
            size: 999,
        },
    ],
}];

pub fn find(name: &str) -> Option<&'static ModelSpec> {
    CATALOGUE.iter().find(|m| m.name == name)
}

/// Where a catalogue model lives under `models_dir` (normally `~/.lumo/models`).
pub fn dir_of(models_dir: &Path, spec: &ModelSpec) -> PathBuf {
    models_dir.join(spec.name)
}

/// Whether all of a catalogue model's files are in place with the right sizes. (Their hashes
/// were checked when they were downloaded.)
pub fn installed(models_dir: &Path, spec: &ModelSpec) -> bool {
    let dir = dir_of(models_dir, spec);
    spec.files.iter().all(|f| {
        std::fs::metadata(dir.join(f.local))
            .map(|m| m.len() == f.size)
            .unwrap_or(false)
    })
}

/// The directory to load `model` from: a catalogue name (default [`DEFAULT_MODEL`]) that's been
/// downloaded, or a directory path.
pub fn resolve(models_dir: &Path, model: Option<&str>) -> Result<PathBuf, String> {
    let model = model.unwrap_or(DEFAULT_MODEL);
    if let Some(spec) = find(model) {
        return if installed(models_dir, spec) {
            Ok(dir_of(models_dir, spec))
        } else {
            Err(format!(
                "the model `{model}` isn't downloaded; run `owl privacy download-model{}`",
                if model == DEFAULT_MODEL {
                    String::new()
                } else {
                    format!(" {model}")
                }
            ))
        };
    }
    let path = PathBuf::from(model);
    if path.join("model.onnx").is_file() {
        Ok(path)
    } else {
        Err(format!(
            "`{model}` is neither a known model ({}) nor a directory with model.onnx, \
             tokenizer.json and config.json",
            CATALOGUE
                .iter()
                .map(|m| m.name)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Download `spec` into `models_dir`, checking every file against its pinned hash. Files go to a
/// scratch directory first, so an interrupted or corrupt download never looks installed.
/// `progress` gets (file, bytes so far, file size).
pub async fn download(
    models_dir: &Path,
    spec: &ModelSpec,
    mut progress: impl FnMut(&str, u64, u64),
) -> Result<PathBuf, String> {
    let client = client()?;
    let target = dir_of(models_dir, spec);
    let scratch = models_dir.join(format!("{}.partial", spec.name));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let result = fetch_all(&client, spec, &scratch, &mut progress).await;
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&target);
    std::fs::rename(&scratch, &target).map_err(|e| format!("{}: {e}", target.display()))?;
    Ok(target)
}

async fn fetch_all(
    client: &reqwest::Client,
    spec: &ModelSpec,
    scratch: &Path,
    progress: &mut impl FnMut(&str, u64, u64),
) -> Result<(), String> {
    for f in spec.files {
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            spec.repo, spec.revision, f.remote
        );
        fetch(
            client,
            &url,
            &scratch.join(f.local),
            f.sha256,
            f.local,
            f.size,
            progress,
        )
        .await?;
    }
    Ok(())
}

/// Download `url` to `dest`, refusing it unless its SHA-256 is `sha256`.
async fn fetch(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha256: &str,
    name: &str,
    size: u64,
    progress: &mut impl FnMut(&str, u64, u64),
) -> Result<(), String> {
    use std::io::Write;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("{url}: HTTP {}", resp.status()));
    }
    let mut out = std::fs::File::create(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let (mut hash, mut got) = (Sha256::new(), 0u64);
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| format!("{url}: {e}"))?;
        hash.update(&chunk);
        out.write_all(&chunk)
            .map_err(|e| format!("{}: {e}", dest.display()))?;
        got += chunk.len() as u64;
        progress(name, got, size);
    }
    out.flush().map_err(|e| e.to_string())?;
    let digest = hex(&hash.finalize());
    if digest != sha256 {
        return Err(format!(
            "{url}: checksum mismatch (expected {sha256}, got {digest}); not installed"
        ));
    }
    Ok(())
}

/// ONNX Runtime, the library that runs the model. It's a separate download, so the program
/// stays small and an update doesn't fetch it again: it lives in `<models dir>/runtime/`.
///
/// It comes from Microsoft's NuGet package, which holds every platform's build in one zip of
/// 121 MB, so only this platform's entry is fetched, with a range request. (GitHub's releases,
/// where it came from before, are gone.)
pub struct Runtime {
    pub os: &'static str,
    pub arch: &'static str,
    /// The library's entry in [`RUNTIME_PACKAGE`]: where its local header starts, and how many
    /// compressed bytes follow the header.
    pub member: &'static str,
    pub offset: u64,
    pub download_size: u64,
    /// The library once inflated, and its SHA-256.
    pub size: u64,
    pub sha256: &'static str,
    /// The size of the same version's library from GitHub's release, where it was downloaded
    /// before, if it differs. That copy was checked against its own hash then, and still works.
    pub github_size: Option<u64>,
}

pub const RUNTIME_VERSION: &str = "1.22.0";

/// Whether this build can load ONNX Runtime at all. Lumo's Linux releases are static musl
/// binaries, and a static binary can't load a shared library.
pub const CAN_LOAD_RUNTIME: bool = !cfg!(all(target_env = "musl", target_feature = "crt-static"));

/// Why the model can't run when [`CAN_LOAD_RUNTIME`] is false.
pub const STATIC_BUILD: &str = "this lumo is a static Linux build, which can't load ONNX \
                                Runtime, so the model can't run on it (the patterns still mask \
                                emails, numbers and keys)";

/// Microsoft.ML.OnnxRuntime on nuget.org. A published version never changes.
pub const RUNTIME_PACKAGE: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.22.0/microsoft.ml.onnxruntime.1.22.0.nupkg";

pub const RUNTIMES: &[Runtime] = &[
    Runtime {
        os: "macos",
        arch: "aarch64",
        member: "runtimes/osx-arm64/native/libonnxruntime.dylib",
        offset: 87_311_774,
        download_size: 9_345_582,
        size: 33_514_304,
        sha256: "6c2f8af5def6e533f17383a4f07dc4eabbd4807d242a478b69f62fcfbe3c1dd3",
        github_size: Some(33_481_272),
    },
    Runtime {
        os: "macos",
        arch: "x86_64",
        member: "runtimes/osx-x64/native/libonnxruntime.dylib",
        offset: 96_657_432,
        download_size: 10_890_575,
        size: 37_737_280,
        sha256: "c3b6c4eb78c7f4b52fb51bfff605176a01cee050f829326bb073ddd22fb42849",
        github_size: Some(37_411_816),
    },
    Runtime {
        os: "linux",
        arch: "x86_64",
        member: "runtimes/linux-x64/native/libonnxruntime.so",
        offset: 79_669_082,
        download_size: 7_640_849,
        size: 21_042_416,
        sha256: "3da6146e14e7b8aaec625dde11d6114c7457c87a5f93d744897da8781e35c673",
        github_size: None,
    },
    Runtime {
        os: "linux",
        arch: "aarch64",
        member: "runtimes/linux-arm64/native/libonnxruntime.so",
        offset: 72_976_898,
        download_size: 6_689_995,
        size: 17_643_256,
        sha256: "0afd69a0ae38c5099fd0e8604dda398ac43dee67cd9c6394b5142b19e82528de",
        github_size: None,
    },
    Runtime {
        os: "windows",
        arch: "x86_64",
        member: "runtimes/win-x64/native/onnxruntime.dll",
        offset: 112_180_386,
        download_size: 4_715_015,
        size: 12_418_080,
        sha256: "579b636403983254346a5c1d80bd28f1519cd1e284cd204f8d4ff41f8d711559",
        github_size: None,
    },
    Runtime {
        os: "windows",
        arch: "aarch64",
        member: "runtimes/win-arm64/native/onnxruntime.dll",
        offset: 107_548_081,
        download_size: 4_619_577,
        size: 12_679_728,
        sha256: "79281671a386ed1baab9dbdbb09fe55f99577011472e9526cf9d0b468bb6bcc7",
        github_size: None,
    },
];

/// The runtime for this computer, if there's an official build for it.
pub fn runtime() -> Option<&'static Runtime> {
    RUNTIMES
        .iter()
        .find(|r| r.os == std::env::consts::OS && r.arch == std::env::consts::ARCH)
}

impl Runtime {
    /// What the extracted library is called: `libonnxruntime.dylib`, `libonnxruntime.so` or
    /// `onnxruntime.dll`.
    pub fn file_name(&self) -> &'static str {
        match self.os {
            "macos" => "libonnxruntime.dylib",
            "windows" => "onnxruntime.dll",
            _ => "libonnxruntime.so",
        }
    }

    pub fn path(&self, models_dir: &Path) -> PathBuf {
        models_dir
            .join("runtime")
            .join(RUNTIME_VERSION)
            .join(self.file_name())
    }

    pub fn installed(&self, models_dir: &Path) -> bool {
        std::fs::metadata(self.path(models_dir))
            .is_ok_and(|m| m.len() == self.size || Some(m.len()) == self.github_size)
    }

    /// Fetch the library's entry from the package, inflate it, and check it against its hash.
    pub async fn download(
        &self,
        models_dir: &Path,
        mut progress: impl FnMut(&str, u64, u64),
    ) -> Result<PathBuf, String> {
        let client = client()?;
        let dest = self.path(models_dir);
        let entry = self.fetch_entry(&client, &mut progress).await?;
        let lib = self.inflate(&entry)?;
        let partial = models_dir.join("runtime.partial");
        dest.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&partial, &lib))
            .and_then(|()| std::fs::rename(&partial, &dest))
            .map_err(|e| {
                let _ = std::fs::remove_file(&partial);
                format!("{}: {e}", dest.display())
            })?;
        Ok(dest)
    }

    /// The entry's local header and compressed data. The header's name and extra field come
    /// first and their length is only known from the header, so a little more is asked for.
    async fn fetch_entry(
        &self,
        client: &reqwest::Client,
        progress: &mut impl FnMut(&str, u64, u64),
    ) -> Result<Vec<u8>, String> {
        const SLACK: u64 = 30 + 1024;
        let end = self.offset + SLACK + self.download_size - 1;
        let resp = client
            .get(RUNTIME_PACKAGE)
            .header(
                reqwest::header::RANGE,
                format!("bytes={}-{end}", self.offset),
            )
            .send()
            .await
            .map_err(|e| format!("{RUNTIME_PACKAGE}: {e}"))?;
        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(format!(
                "{RUNTIME_PACKAGE}: HTTP {} (expected part of the file)",
                resp.status()
            ));
        }
        let total = SLACK + self.download_size;
        let mut body = resp.bytes_stream();
        let mut entry = Vec::with_capacity(total as usize);
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| format!("{RUNTIME_PACKAGE}: {e}"))?;
            entry.extend_from_slice(&chunk);
            progress("onnxruntime", (entry.len() as u64).min(total), total);
            if entry.len() as u64 > total {
                return Err(format!("{RUNTIME_PACKAGE}: sent more than was asked for"));
            }
        }
        Ok(entry)
    }

    /// The library out of its zip entry: deflated, named as expected, and with the right hash.
    fn inflate(&self, entry: &[u8]) -> Result<Vec<u8>, String> {
        use std::io::Read;
        let bad = |why: &str| format!("ONNX Runtime's download {why}; not installed");
        let u16_at = |i: usize| {
            entry
                .get(i..i + 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
        };
        if entry.get(..4) != Some(&[0x50, 0x4b, 0x03, 0x04][..]) {
            return Err(bad("isn't the entry expected"));
        }
        let (Some(method), Some(name_len), Some(extra_len)) = (u16_at(8), u16_at(26), u16_at(28))
        else {
            return Err(bad("was cut short"));
        };
        let name_end = 30 + name_len as usize;
        if entry.get(30..name_end) != Some(self.member.as_bytes()) || method != 8 {
            return Err(bad("isn't the entry expected"));
        }
        let start = name_end + extra_len as usize;
        let Some(data) = entry.get(start..start + self.download_size as usize) else {
            return Err(bad("was cut short"));
        };
        let mut lib = Vec::with_capacity(self.size as usize);
        flate2::read::DeflateDecoder::new(data)
            .take(self.size + 1)
            .read_to_end(&mut lib)
            .map_err(|e| bad(&format!("couldn't be unpacked ({e})")))?;
        let digest = hex(&Sha256::digest(&lib));
        if lib.len() as u64 != self.size || digest != self.sha256 {
            return Err(bad(&format!(
                "has checksum {digest}, expected {}",
                self.sha256
            )));
        }
        Ok(lib)
    }
}

fn client() -> Result<reqwest::Client, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .user_agent(concat!("lumo-code/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_is_well_formed() {
        assert!(find(DEFAULT_MODEL).is_some());
        for m in CATALOGUE {
            assert_eq!(m.revision.len(), 40, "{} must pin a commit", m.name);
            for local in ["model.onnx", "tokenizer.json", "config.json"] {
                assert!(
                    m.files.iter().any(|f| f.local == local),
                    "{} {local}",
                    m.name
                );
            }
            for f in m.files {
                assert_eq!(f.sha256.len(), 64);
                assert!(f.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
    }

    #[test]
    fn runtimes_are_well_formed() {
        assert!(RUNTIME_PACKAGE.contains(RUNTIME_VERSION));
        for r in RUNTIMES {
            assert_eq!(r.sha256.len(), 64, "{} {}", r.os, r.arch);
            assert!(r.member.starts_with("runtimes/") && r.member.contains("/native/"));
            assert!(r.size > 1_000_000 && r.download_size > 1_000_000);
            assert!(r.download_size < r.size, "the entries are deflated");
        }
        // One per supported platform, none twice.
        for r in RUNTIMES {
            assert_eq!(
                RUNTIMES
                    .iter()
                    .filter(|o| (o.os, o.arch) == (r.os, r.arch))
                    .count(),
                1
            );
        }
        let r = runtime().expect("a runtime for the machine running the tests");
        let d = tempfile::tempdir().unwrap();
        assert!(!r.installed(d.path()));
        assert!(r.path(d.path()).ends_with(r.file_name()));
    }

    /// A zip local header and data, as the package's would be, for `lib` deflated.
    fn zip_entry(name: &str, lib: &[u8]) -> (Vec<u8>, u64) {
        use std::io::Write;
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(lib).unwrap();
        let data = z.finish().unwrap();
        let mut e = vec![0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 8, 0];
        e.extend([0u8; 16]);
        e.extend((name.len() as u16).to_le_bytes());
        e.extend(4u16.to_le_bytes());
        e.extend(name.as_bytes());
        e.extend([0u8; 4]);
        e.extend(&data);
        e.extend([0u8; 100]); // the rest of the range: the next entry's start
        (e, data.len() as u64)
    }

    #[test]
    fn the_library_is_taken_out_of_its_entry_and_checked() {
        let lib = vec![7u8; 2_000_000];
        let name = "runtimes/linux-x64/native/libonnxruntime.so";
        let (entry, packed) = zip_entry(name, &lib);
        let digest: &'static str = Box::leak(hex(&Sha256::digest(&lib)).into_boxed_str());
        let rt = Runtime {
            os: "linux",
            arch: "x86_64",
            member: name,
            offset: 0,
            download_size: packed,
            size: lib.len() as u64,
            sha256: digest,
            github_size: None,
        };
        assert_eq!(rt.inflate(&entry).unwrap(), lib);

        let wrong = Runtime {
            sha256: "0000000000000000000000000000000000000000000000000000000000000000",
            ..rt
        };
        assert!(wrong.inflate(&entry).unwrap_err().contains("checksum"));
        let other = Runtime {
            member: "runtimes/win-x64/native/onnxruntime.dll",
            ..wrong
        };
        assert!(
            other
                .inflate(&entry)
                .unwrap_err()
                .contains("isn't the entry")
        );
        assert!(rt_cut(&entry).contains("cut short"));
    }

    fn rt_cut(entry: &[u8]) -> String {
        let rt = Runtime {
            os: "linux",
            arch: "x86_64",
            member: "runtimes/linux-x64/native/libonnxruntime.so",
            offset: 0,
            download_size: 10_000_000,
            size: 1,
            sha256: "",
            github_size: None,
        };
        rt.inflate(&entry[..200]).unwrap_err()
    }

    /// The real download, from nuget.org, for every platform: each pinned offset, size and
    /// hash still matches the package. `cargo test -p lumo-llm -- --ignored onnx_runtime`.
    #[tokio::test]
    #[ignore]
    async fn downloads_the_onnx_runtime_for_every_platform() {
        for r in RUNTIMES {
            let d = tempfile::tempdir().unwrap();
            let path = r
                .download(d.path(), |_, _, _| {})
                .await
                .unwrap_or_else(|e| panic!("{} {}: {e}", r.os, r.arch));
            assert!(r.installed(d.path()), "{}", path.display());
        }
    }

    #[test]
    fn resolves_names_and_paths() {
        let d = tempfile::tempdir().unwrap();
        let e = resolve(d.path(), None).unwrap_err();
        assert!(e.contains("owl privacy download-model"), "{e}");
        assert!(
            resolve(d.path(), Some("nope"))
                .unwrap_err()
                .contains("bert-base-ner")
        );
        let own = d.path().join("own");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("model.onnx"), b"x").unwrap();
        assert_eq!(resolve(d.path(), own.to_str()).unwrap(), own);
    }

    #[test]
    fn installed_checks_sizes() {
        let d = tempfile::tempdir().unwrap();
        let spec = find(DEFAULT_MODEL).unwrap();
        let dir = dir_of(d.path(), spec);
        std::fs::create_dir_all(&dir).unwrap();
        for f in spec.files {
            std::fs::write(dir.join(f.local), b"short").unwrap();
        }
        assert!(!installed(d.path(), spec));
    }
}
