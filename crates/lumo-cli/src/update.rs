//! `lumo update`: replace this binary with the latest build, as `install.sh` would install it.
//!
//! Builds come from the published releases (or, with `LUMO_REF`, the GitLab CI `dist` job of a
//! branch or tag): `lumo-<target>.tar.gz` (`.zip` on Windows), its `.sha256`, and a `VERSION`
//! file, so finding the latest version needs one small download, and a mirror works too.
//!
//! The download host is not trusted: it is served through a CDN from object storage, so whoever
//! can change an archive there can change its `.sha256` and `VERSION` too. What decides the
//! version and the archive's hash is `release.txt`, signed in CI with the release key whose public
//! half is [`RELEASE_KEY`]. Nothing is unpacked or run unless that signature verifies.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sha2::Digest;

const GITLAB: &str = "https://gitlab.protontech.ch";
const PROJECT: &str = "lumo%2Flumo-code";
/// Where the builds are published, so updating needs no token. The CI builds' own URL is
/// [`artifact_url`], which does need one.
const PAGES: &str = "https://lumo-code-8406bf.gitlab-pages.protontech.ch/download";
/// Where releases are published, each version under `<version>/` and the newest also under
/// `latest/`. Every build updates from here unless `LUMO_REF` asks for GitLab; `LUMO_RELEASES_URL`
/// at build time points a build somewhere else, such as a test server.
const RELEASES: &str = match option_env!("LUMO_RELEASES_URL") {
    Some(url) => url,
    None => "https://lumo.protondownload.com/code",
};
const REPO_URL: &str = "https://gitlab.protontech.ch/lumo/lumo-code.git";
/// The same repository over SSH, which needs a key rather than a token.
const REPO_SSH_URL: &str = "git@gitlab.protontech.ch:lumo/lumo-code.git";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// The Ed25519 public key that signs `release.txt` (see `scripts/sign-release.sh`). The private
/// half is the masked, protected CI variable `LUMO_RELEASE_SIGNING_KEY`. A build pointed at a test
/// server with `LUMO_RELEASES_URL` can name that server's key, as hex, in `LUMO_RELEASE_PUBKEY`.
const RELEASE_KEY: [u8; 32] = match option_env!("LUMO_RELEASE_PUBKEY") {
    Some(hex) => decode_key(hex),
    None => decode_key("30db9006dde5a653ae2e341d194c6fa5a351b57b944c5e8735e640f0e609a7dd"),
};
/// The signed list of a release's version and archive hashes, and its detached signature (the
/// raw 64 bytes, as `openssl pkeyutl -sign -rawin` writes them).
const MANIFEST: &str = "release.txt";
const MANIFEST_SIG: &str = "release.txt.sig";
/// The manifest's first line, so a signature made with this key over anything else isn't taken
/// for a release.
const MANIFEST_HEADER: &str = "lumo-code release v1";

const fn decode_key(hex: &str) -> [u8; 32] {
    const fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("the release key isn't hex"),
        }
    }
    let b = hex.as_bytes();
    assert!(b.len() == 64, "the release key is 32 bytes of hex");
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = nibble(b[2 * i]) << 4 | nibble(b[2 * i + 1]);
        i += 1;
    }
    out
}

/// A release manifest whose signature verified: the version and each archive's SHA-256.
#[derive(Debug)]
struct Manifest {
    version: String,
    sums: std::collections::HashMap<String, String>,
}

impl Manifest {
    /// Check `sig` over `text` with `key`, then read it. Fails on a bad signature, on anything
    /// that isn't the expected layout, and on a version that isn't a plain dotted number.
    fn verify(key: &[u8; 32], text: &[u8], sig: &[u8]) -> Result<Self> {
        use ed25519_dalek::{Signature, VerifyingKey};
        let key = VerifyingKey::from_bytes(key).context("the built-in release key is invalid")?;
        let sig: [u8; 64] = sig
            .try_into()
            .map_err(|_| anyhow::anyhow!("{MANIFEST_SIG} isn't a 64-byte Ed25519 signature"))?;
        key.verify_strict(text, &Signature::from_bytes(&sig))
            .map_err(|_| {
                anyhow::anyhow!("{MANIFEST} isn't signed with the Lumo Code release key")
            })?;
        let text = std::str::from_utf8(text).context("release.txt isn't text")?;
        let mut lines = text.lines();
        if lines.next() != Some(MANIFEST_HEADER) {
            bail!("{MANIFEST} isn't a Lumo Code release manifest");
        }
        let version = lines
            .next()
            .and_then(|l| l.strip_prefix("version "))
            .map(str::trim)
            .filter(|v| parse(v).is_some())
            .context("release.txt names no version")?
            .to_string();
        let mut sums = std::collections::HashMap::new();
        for line in lines.filter(|l| !l.trim().is_empty()) {
            let (hash, name) = line
                .split_once("  ")
                .with_context(|| format!("{MANIFEST}: bad line {line:?}"))?;
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("{MANIFEST}: bad hash for {name}");
            }
            sums.insert(name.trim().to_string(), hash.to_ascii_lowercase());
        }
        Ok(Self { version, sums })
    }
}

/// Fetch and verify the manifest at `src`.
async fn fetch_manifest(http: &reqwest::Client, src: &Source) -> Result<Manifest> {
    let text = fetch(http, src, MANIFEST).await.with_context(|| {
        format!(
            "{} has no signed {MANIFEST}, so this update can't be checked; nothing was changed",
            src.describe()
        )
    })?;
    let sig = fetch(http, src, MANIFEST_SIG).await?;
    Manifest::verify(&RELEASE_KEY, &text, &sig)
        .with_context(|| format!("from {}; nothing was changed", src.describe()))
}

/// Refuse to install a release older than `current` unless the user named that version and
/// passed `--force`: an old release's manifest is validly signed, so a host can serve it again.
fn refuse_downgrade(version: &str, current: &str, pinned: bool, force: bool) -> Result<()> {
    let older = !strictly_newer(version, current) && parse(version) != parse(current);
    if older && !(pinned && force) {
        bail!(
            "{version} is older than this Owl ({current}); nothing was changed. To go back \
             to it, run `owl update --version {version} --force`"
        );
    }
    Ok(())
}

/// Whether `candidate` is a strictly later release than `current`. Unlike [`newer`], an
/// unparseable version is never later.
fn strictly_newer(candidate: &str, current: &str) -> bool {
    matches!((parse(candidate), parse(current)), (Some(a), Some(b)) if a > b)
}
/// The commit this binary was built from, empty for a CI build (see build.rs).
const SOURCE_REV: &str = env!("LUMO_SOURCE_REV");

pub struct Options {
    pub check: bool,
    pub version: Option<String>,
    pub force: bool,
}

/// The release target for this build. Linux releases are static musl builds, which also run
/// where a local build would have used glibc.
fn release_target() -> String {
    env!("LUMO_TARGET").replace("-linux-gnu", "-linux-musl")
}

fn archive_name(target: &str) -> String {
    if target.contains("windows") {
        format!("lumo-{target}.zip")
    } else {
        format!("lumo-{target}.tar.gz")
    }
}

/// Where the build files are, and the GitLab token to send (never sent to a mirror).
struct Source {
    mirror: Option<String>,
    git_ref: String,
    token: Option<String>,
    /// The releases base when `mirror` is its `latest/`, so the files can come from the version's
    /// own folder once VERSION is read: `latest/` changes under a release being published.
    releases: Option<String>,
}

impl Source {
    /// The latest build on main, published on Pages, which is public: `LUMO_REF=main`.
    fn pages() -> Self {
        Self {
            mirror: Some(PAGES.to_string()),
            git_ref: "main".into(),
            token: None,
            releases: None,
        }
    }

    /// Published releases under `base`: `latest/`, or `version`'s own folder. No token.
    fn releases(base: &str, version: Option<&str>) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            mirror: Some(format!("{base}/{}", version.unwrap_or("latest"))),
            git_ref: String::new(),
            token: None,
            releases: version.is_none().then(|| base.to_string()),
        }
    }

    /// For `latest/`, the folder of `version`, which VERSION there named; any other source as is.
    fn at(self, version: &str) -> Self {
        match &self.releases {
            Some(base) => Self::releases(base, Some(version)),
            None => self,
        }
    }

    /// The CI builds on GitLab, which need a token. `ref_override` is `LUMO_REF`.
    fn ci(ref_override: Option<String>) -> Result<Self> {
        let token = std::env::var("GITLAB_TOKEN")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(glab_token);
        Self::ci_with(ref_override, token)
    }

    /// [`Source::ci`] with the token given, so a test doesn't depend on the machine's `glab`
    /// login.
    fn ci_with(ref_override: Option<String>, token: Option<String>) -> Result<Self> {
        let git_ref = ref_override.unwrap_or_else(|| "main".into());
        let Some(token) = token else {
            bail!(
                "the {git_ref} builds are on GitLab, which needs a token: make one with the \
                 read_api scope at {GITLAB}/-/user_settings/personal_access_tokens?name=lumo-update&scopes=read_api \
                 and set GITLAB_TOKEN to it (or sign in with `glab auth login --hostname {}`). \
                 Without LUMO_REF, `owl update` installs the latest release from {RELEASES}.",
                GITLAB.trim_start_matches("https://")
            );
        };
        Ok(Self {
            mirror: None,
            git_ref,
            token: Some(token),
            releases: None,
        })
    }

    /// Pick the source for this update: published releases, which need no token, so an update
    /// works however the binary was installed. Only `LUMO_REF` asks for GitLab: the CI builds of
    /// that ref, or Pages for `main`.
    fn new(version: Option<&str>) -> Result<Self> {
        let env = |k| std::env::var(k).ok().filter(|v: &String| !v.is_empty());
        if let Some(url) = env("LUMO_DOWNLOAD_URL") {
            return Ok(Self {
                mirror: Some(url.trim_end_matches('/').to_string()),
                git_ref: String::new(),
                token: None,
                releases: None,
            });
        }
        match env("LUMO_REF") {
            None => Ok(Self::releases(RELEASES, version)),
            Some(git_ref) if git_ref == "main" => Ok(Self::pages()),
            Some(git_ref) => Self::ci(Some(git_ref)),
        }
    }

    fn url(&self, file: &str) -> String {
        match &self.mirror {
            Some(base) => format!("{base}/{file}"),
            None => artifact_url(&self.git_ref, file),
        }
    }

    fn describe(&self) -> String {
        match &self.mirror {
            Some(base) => base.clone(),
            None => format!("the {} builds on {GITLAB}", self.git_ref),
        }
    }
}

/// Whether `LUMO_CODE_SSH` asks for the source build over SSH instead of the CI builds.
fn ssh_requested() -> bool {
    match std::env::var("LUMO_CODE_SSH").ok().as_deref() {
        Some(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        None => false,
    }
}

/// How this binary came to be, so an update goes and gets the same kind of build. A CI build
/// knows nothing of its commit; one built from a checkout carries it (see build.rs).
#[derive(Debug, PartialEq)]
enum Built {
    Ci,
    /// Built from a checkout at this short SHA.
    Source(String),
}

fn built_from(rev: &str) -> Built {
    if rev.is_empty() {
        Built::Ci
    } else {
        Built::Source(rev.into())
    }
}

/// Whether a source build should be rebuilt: only when the ref moved to a different commit, since
/// a source build's version number is the same as main's until a tag is cut.
fn revision_differs(head: &str, current: &str) -> bool {
    let head = head.trim();
    let current = current.trim();
    !head.is_empty() && head != current
}

fn artifact_url(git_ref: &str, file: &str) -> String {
    format!("{GITLAB}/api/v4/projects/{PROJECT}/jobs/artifacts/{git_ref}/raw/dist/{file}?job=dist")
}

/// The token `glab` is signed in to our GitLab with, if it is.
fn glab_token() -> Option<String> {
    let out = std::process::Command::new("glab")
        .args(["config", "get", "token", "--host"])
        .arg(GITLAB.trim_start_matches("https://"))
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let token = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !token.is_empty()).then_some(token)
}

fn parse(v: &str) -> Option<Vec<u64>> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    core.split('.').map(|p| p.parse().ok()).collect()
}

fn newer(candidate: &str, current: &str) -> bool {
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => candidate.trim() != current.trim(),
    }
}

/// Where the deb and rpm put the binary: `dst` in nix/packaging/nfpm.json, literal for both
/// formats and every architecture. /bin is the same file on a system without usrmerge; with it,
/// `run` canonicalizes and the path arrives as /usr/bin. Anywhere else is the user's own.
const PACKAGE_BINS: [&str; 2] = ["/usr/bin", "/bin"];

/// How this binary was installed, as one word for telemetry: `brew`, `cargo`, `nix`, `package`
/// (deb or rpm), `source` (a build from a checkout) or `script` (`install.sh`, `install.ps1` or
/// `lumo update`).
pub fn install_method() -> &'static str {
    std::env::current_exe().map_or("script", |exe| install_kind(&exe))
}

fn install_kind(exe: &Path) -> &'static str {
    let p = exe.to_string_lossy().replace('\\', "/");
    if p.contains("/Cellar/") || p.contains("/homebrew/") || p.contains("linuxbrew/") {
        "brew"
    } else if p.contains("/.cargo/bin/") {
        "cargo"
    } else if p.starts_with("/nix/store/") {
        "nix"
    } else if p.contains("target/") && (p.contains("/debug/") || p.contains("/release/")) {
        "source"
    } else if PACKAGE_BINS
        .iter()
        .any(|d| exe.parent() == Some(Path::new(d)))
    {
        "package"
    } else {
        "script"
    }
}

/// How this binary was installed, when something other than `lumo update` should update it.
pub(crate) fn managed_by(exe: &Path) -> Option<String> {
    let p = exe.to_string_lossy().replace('\\', "/");
    if p.contains("/Cellar/") || p.contains("/homebrew/") || p.contains("linuxbrew/") {
        return Some("Homebrew; update it with `brew upgrade protonlumo/tap/lumo`".into());
    }
    if p.contains("/.cargo/bin/") {
        return Some(format!(
            "cargo; update it with `cargo install --locked --git {REPO_URL} lumo-cli`"
        ));
    }
    if p.contains("target/") && (p.contains("/debug/") || p.contains("/release/")) {
        return Some("a source build; pull and rebuild instead".into());
    }
    // The packages' one destination (nix/packaging/nfpm.json) plus /bin, the same file
    // without usrmerge. A root run would otherwise succeed and leave the binary newer than the
    // package database claims. /usr/local stays the user's own.
    let bin_dir = exe.parent();
    if PACKAGE_BINS.iter().any(|d| bin_dir == Some(Path::new(d))) {
        return Some(
            "the system package manager; upgrade it with `apt-get install --only-upgrade lumo` \
             (Debian/Ubuntu) or `dnf upgrade lumo` (Fedora/RHEL)"
                .into(),
        );
    }
    None
}

fn client() -> Result<reqwest::Client> {
    client_with(Duration::from_secs(30), Duration::from_secs(300))
}

fn client_with(connect: Duration, total: Duration) -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(reqwest::Client::builder()
        .connect_timeout(connect)
        .timeout(total)
        .user_agent(concat!("lumo-code/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

async fn fetch(http: &reqwest::Client, src: &Source, file: &str) -> Result<Vec<u8>> {
    let url = src.url(file);
    let mut req = http.get(&url);
    if let Some(token) = &src.token {
        req = req.header("PRIVATE-TOKEN", token);
    }
    let r = req
        .send()
        .await
        .with_context(|| format!("couldn't reach {}", src.describe()))?;
    match r.status().as_u16() {
        200..=299 => Ok(r.bytes().await?.to_vec()),
        401 | 403 if src.token.is_some() => bail!(
            "GitLab refused the token (HTTP {}): check that GITLAB_TOKEN is current and has the \
             read_api scope",
            r.status().as_u16()
        ),
        404 => bail!(
            "{file} isn't in {} (has a dist job finished there?)",
            src.describe()
        ),
        s => bail!("{file} from {}: HTTP {s}", src.describe()),
    }
}

/// Run `git` in `dir`, failing with the command and what it said.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("couldn't run `git {}`", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Clone `repo` at `git_ref` into `dir` over SSH, shallowly, and return its short SHA. Branches
/// and tags both work, and git refuses a fetch of a ref it doesn't know, so try both.
fn clone_over_ssh(repo: &str, git_ref: &str, dir: &Path) -> Result<String> {
    git(dir, &["init", "--quiet", "."])?;
    git(dir, &["remote", "add", "origin", repo])?;
    let heads = ["refs/heads/", "refs/tags/"];
    let mut last = None;
    for prefix in heads {
        match git(
            dir,
            &[
                "fetch",
                "--quiet",
                "--depth",
                "1",
                "--no-tags",
                "origin",
                &format!("{prefix}{git_ref}"),
            ],
        ) {
            Ok(_) => {
                last = None;
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    if let Some(e) = last {
        return Err(e).with_context(|| format!("couldn't fetch {git_ref} from {repo} over SSH"));
    }
    git(
        dir,
        &["checkout", "--quiet", "--force", "--detach", "FETCH_HEAD"],
    )?;
    git(dir, &["rev-parse", "--short", "HEAD"])
}

/// Build `lumo` from a checkout of `repo` at `git_ref` taken over SSH, and put it where `exe` is.
/// This is what `install.sh` with LUMO_CODE_SSH does, so an SSH install can update itself without
/// a GitLab token. There's no checksum to check: the repository, reached by SSH, is the trust
/// anchor, as it is for `cargo install --git`.
async fn update_from_source(exe: &Path, git_ref: &str, opts: &Options) -> Result<()> {
    if !has_cargo() {
        bail!(
            "building from the repository needs a Rust toolchain, 1.88 or newer. Install one with \
             `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`, or set GITLAB_TOKEN \
             (read_api) to download a CI build instead"
        );
    }
    let dir = exe.parent().context("the binary has no parent directory")?;
    // Build in a directory next to the target, not in the system temp dir: a rename can't cross
    // devices, and /tmp is often a tmpfs. That also keeps cargo's target dir off a small tmpfs.
    let tmp = tempfile::Builder::new()
        .prefix(".lumo-update-src-")
        .tempdir_in(dir)
        .with_context(|| {
            format!(
                "can't write to {}; rerun the installer, or update with the permissions that \
                 directory needs",
                dir.display()
            )
        })?;
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir)?;

    eprintln!("Fetching {REPO_SSH_URL} ({git_ref}) over SSH...");
    let head = clone_over_ssh(REPO_SSH_URL, git_ref, &repo_dir)?;
    let built = built_from(SOURCE_REV);
    // A source build's version number is main's until a tag is cut, so the commit is what says
    // whether there's anything new.
    let behind = match &built {
        Built::Source(current) => revision_differs(&head, current),
        Built::Ci => true,
    };
    if opts.check {
        if behind {
            println!("Owl {CURRENT} is behind {git_ref} ({head}). Run `owl update`.");
        } else {
            println!("Owl {CURRENT} ({head}) is the latest on {git_ref}.");
        }
        return Ok(());
    }
    if !behind && !opts.force {
        println!("Owl {CURRENT} ({head}) is the latest on {git_ref}.");
        return Ok(());
    }

    eprintln!("Building {git_ref} ({head})... cargo needs a few minutes the first time.");
    let status = tokio::process::Command::new("cargo")
        .args(["build", "--release", "--locked", "-p", "lumo-cli"])
        .current_dir(&repo_dir)
        .status()
        .await
        .context("couldn't run `cargo` to build the update")?;
    if !status.success() {
        bail!("cargo exited with {status}; nothing was changed");
    }

    let bin = if cfg!(windows) { "lumo.exe" } else { "lumo" };
    // The build lands under target/<triple>/release or just target/release; find it rather than
    // guess which of the two this host uses.
    let found = walk_release(&repo_dir.join("target"), bin)?;
    let new = found.context(format!(
        "cargo reported success but there's no {bin} under {}/target",
        repo_dir.display()
    ))?;

    let ran = tokio::process::Command::new(&new)
        .arg("--version")
        .output()
        .await
        .context("the freshly built owl doesn't run on this machine")?;
    if !ran.status.success() {
        bail!("the freshly built owl doesn't run on this machine; nothing was changed");
    }

    replace(&new, exe)?;
    let version = String::from_utf8_lossy(&ran.stdout).trim().to_string();
    match built {
        Built::Source(current) => println!("Updated Owl {current} -> {head} ({version})."),
        Built::Ci => println!("Replaced the CI build with one from {git_ref} ({head}): {version}."),
    }
    Ok(())
}

fn has_cargo() -> bool {
    std::process::Command::new("cargo")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Look for `bin` in `<target>/*/release/` and `<target>/release/`, newest first.
fn walk_release(target: &Path, bin: &str) -> Result<Option<PathBuf>> {
    let mut hits: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut dirs = vec![target.join("release")];
    if let Ok(entries) = std::fs::read_dir(target) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path.join("release"));
            }
        }
    }
    for dir in dirs {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            let mtime = candidate
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            hits.push((mtime, candidate));
        }
    }
    hits.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    Ok(hits.into_iter().next().map(|(_, p)| p))
}

pub async fn run(opts: Options) -> Result<()> {
    if OWL_UPDATES_OFF {
        if opts.check {
            return crate::release_check::check_now().await;
        }
        // Owl's own releases (never Proton's): only when `owl update` is run by hand.
        return crate::release_check::install_now(opts.version.as_deref(), opts.force).await;
    }
    let exe = std::env::current_exe()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    cleanup_old(&exe);

    // Before the SSH branch, which also writes next to the binary and would bypass this.
    if let Some(how) = managed_by(&exe)
        && !opts.force
    {
        bail!(
            "this owl ({}) was installed with {how} (or pass --force)",
            exe.display()
        );
    }

    // SSH mode: no token and no artifacts. Build the ref from the repository here, which is what
    // install.sh did when it installed this binary. A mirror still wins when one is set.
    if ssh_requested() && std::env::var_os("LUMO_DOWNLOAD_URL").is_none() {
        let git_ref = std::env::var("LUMO_REF")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| match &opts.version {
                Some(v) => format!("v{}", v.trim_start_matches('v')),
                None => "main".into(),
            });
        return update_from_source(&exe, &git_ref, &opts).await;
    }

    let http = client()?;
    let pinned = opts
        .version
        .as_deref()
        .map(|v| v.trim_start_matches('v').to_string());
    let src = Source::new(pinned.as_deref())?;
    // The version and the archive's hash come from the signed manifest only: VERSION and the
    // .sha256 files sit on the same host as the archives, so they can't vouch for them.
    let manifest = fetch_manifest(&http, &src).await?;
    let latest = manifest.version.clone();
    match &pinned {
        Some(v) if parse(v) != parse(&latest) => bail!(
            "the signed {MANIFEST} at {} is for {latest}, not {v}; nothing was changed",
            src.describe()
        ),
        Some(_) => {}
        None => State::remember(&lumo_core::lumo_home(), &latest),
    }

    if opts.check {
        if strictly_newer(&latest, CURRENT) {
            println!("Owl {latest} is available (you have {CURRENT}). Run `owl update`.");
        } else {
            println!("Owl {CURRENT} is up to date.");
        }
        return Ok(());
    }
    if !strictly_newer(&latest, CURRENT) && pinned.is_none() && !opts.force {
        println!("Owl {CURRENT} is up to date.");
        return Ok(());
    }
    refuse_downgrade(&latest, CURRENT, pinned.is_some(), opts.force)?;

    let src = src.at(&latest);
    let target = release_target();
    let name = archive_name(&target);
    let want = manifest
        .sums
        .get(&name)
        .with_context(|| format!("the signed {MANIFEST} for {latest} lists no {name}"))?
        .clone();
    eprintln!(
        "Downloading Owl {latest} for {target} from {}...",
        src.describe()
    );
    let archive = fetch(&http, &src, &name).await?;
    let got = hex::encode(sha2::Sha256::digest(&archive));
    if want != got {
        bail!(
            "{name} doesn't match the signed {MANIFEST} (expected {want}, got {got}); nothing \
             was changed"
        );
    }

    let dir = exe.parent().context("the binary has no parent directory")?;
    // Unpack next to the binary, so the final rename stays on one filesystem.
    let tmp = tempfile::Builder::new()
        .prefix(".lumo-update-")
        .tempdir_in(dir)
        .with_context(|| {
            format!(
                "can't write to {}; rerun the installer, or update with the permissions that \
                 directory needs",
                dir.display()
            )
        })?;
    let archive_path = tmp.path().join(&name);
    std::fs::write(&archive_path, &archive)?;
    let status = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive_path)
        .arg("-C")
        .arg(tmp.path())
        .status()
        .context("couldn't run `tar` to unpack the update")?;
    if !status.success() {
        bail!("`tar` couldn't unpack {name}");
    }
    let bin = if cfg!(windows) { "lumo.exe" } else { "lumo" };
    let new = tmp.path().join(bin);
    if !new.is_file() {
        bail!("{name} has no {bin}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    }
    let ran = std::process::Command::new(&new)
        .arg("--version")
        .output()
        .context("the downloaded owl doesn't run on this machine")?;
    if !ran.status.success() {
        bail!("the downloaded owl doesn't run on this machine");
    }

    replace(&new, &exe)?;
    println!(
        "Updated Owl {CURRENT} -> {latest} ({}).",
        String::from_utf8_lossy(&ran.stdout).trim()
    );
    Ok(())
}

/// What a session does about a newer release as it starts: `updates` in `config.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    /// Ask before installing it.
    #[default]
    Ask,
    /// Install it without asking.
    Auto,
    /// Never check.
    Off,
}

/// How often a session start checks for a release.
const CHECK_EVERY_MS: u64 = 24 * 60 * 60 * 1000;
const STATE_FILE: &str = "update-check.json";
/// Set on the lumo a startup update restarts into. If VERSION ever named a release whose binary
/// reports an older version, it would otherwise offer the same update forever.
const RESTARTED: &str = "LUMO_UPDATED";

/// The last release check, in `$LUMO_HOME/update-check.json`.
#[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct State {
    #[serde(default)]
    checked_ms: u64,
    #[serde(default)]
    latest: Option<String>,
    /// A release the user chose to skip.
    #[serde(default)]
    skipped: Option<String>,
}

impl State {
    fn load(home: &Path) -> Self {
        std::fs::read(home.join(STATE_FILE))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn save(&self, home: &Path) {
        let _ = std::fs::create_dir_all(home);
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(home.join(STATE_FILE), text + "\n");
        }
    }

    /// Record that `latest` is the newest release, as of now.
    fn remember(home: &Path, latest: &str) {
        let mut state = Self::load(home);
        state.checked_ms = lumo_core::now_ms();
        state.latest = Some(latest.to_string());
        state.save(home);
    }

    /// The release to offer: newer than this one and not skipped.
    fn offer(&self) -> Option<&str> {
        let latest = self.latest.as_deref()?;
        (newer(latest, CURRENT) && self.skipped.as_deref() != Some(latest)).then_some(latest)
    }

    fn due(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.checked_ms) >= CHECK_EVERY_MS
    }
}

fn policy(home: &Path) -> Policy {
    if std::env::var_os("LUMO_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty()) {
        return Policy::Off;
    }
    std::fs::read(home.join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|config| serde_json::from_value(config.get("updates")?.clone()).ok())
        .unwrap_or_default()
}

/// Look up the latest release and remember it, quietly: a session is starting, and the answer is
/// for the next one.
async fn refresh(home: PathBuf) {
    let Ok(src) = Source::new(None) else { return };
    let Ok(http) = client_with(Duration::from_secs(5), Duration::from_secs(15)) else {
        return;
    };
    // Only a version from a verified manifest is remembered, so the host can't make every
    // session offer a release that doesn't exist.
    if let Ok(manifest) = fetch_manifest(&http, &src).await {
        State::remember(&home, &manifest.version);
    }
}

enum Answer {
    Yes,
    No,
    Always,
    Skip,
}

fn ask(latest: &str) -> Answer {
    use std::io::{BufRead, Write};
    eprintln!("Owl {latest} is available (you have {CURRENT}).");
    eprint!(
        "Update now? [y] yes · [n] not now · [a] always, without asking · [s] skip this version: "
    );
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return Answer::No;
    }
    match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => Answer::Yes,
        "a" | "always" => Answer::Always,
        "s" | "skip" => Answer::Skip,
        _ => Answer::No,
    }
}

/// Owl: the updater is off for good (see `on_start` and `run`).
const OWL_UPDATES_OFF: bool = true;

/// As an interactive session starts: offer or install a newer release found by an earlier
/// check, and start a check in the background if one is due. Never waits on the network unless
/// it's installing. Returns a notice for the session.
pub async fn on_start(home: &Path) -> Option<String> {
    // Owl never checks for or installs Proton's releases: they would replace Owl with Lumo Code.
    // Its own release check only tells you (and only if you turned it on).
    if OWL_UPDATES_OFF {
        return crate::release_check::on_start(home).await;
    }
    let policy = policy(home);
    // Source builds track commits and LUMO_REF or SSH builds another channel; `lumo update`
    // handles those when asked.
    if policy == Policy::Off
        || std::env::var_os(RESTARTED).is_some()
        || !SOURCE_REV.is_empty()
        || std::env::var_os("LUMO_REF").is_some_and(|v| !v.is_empty())
        || ssh_requested()
    {
        return None;
    }
    let mut state = State::load(home);
    if state.due(lumo_core::now_ms()) {
        tokio::spawn(refresh(home.to_path_buf()));
    }
    let latest = state.offer()?.to_string();
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    if let Some(how) = managed_by(&exe) {
        return Some(format!(
            "Owl {latest} is available (you have {CURRENT}). This Owl was installed with {how}."
        ));
    }
    if policy == Policy::Ask {
        match ask(&latest) {
            Answer::Yes => {}
            Answer::No => return None,
            Answer::Always => {
                match lumo_tools::config::edit(home, |config| {
                    config.insert("updates".into(), "auto".into());
                }) {
                    Ok(()) => eprintln!(
                        "New releases now install as Owl starts. Set \"updates\" in {} to \
                         \"ask\" or \"off\" to change that.",
                        home.join("config.json").display()
                    ),
                    Err(e) => eprintln!("warning: couldn't save that choice: {e}"),
                }
            }
            Answer::Skip => {
                state.skipped = Some(latest.clone());
                state.save(home);
                eprintln!("Skipping {latest}. `owl update` installs it any time.");
                return None;
            }
        }
    }
    let installed = run(Options {
        check: false,
        version: Some(latest.clone()),
        force: false,
    })
    .await;
    if let Err(e) = installed {
        return Some(format!(
            "Couldn't update to Owl {latest}: {e:#}. `owl update` tries again."
        ));
    }
    match restart(&exe) {
        Ok(()) => Some(format!(
            "Owl {latest} is installed; it starts the next time you run owl."
        )),
        Err(e) => Some(format!(
            "Owl {latest} is installed, but couldn't restart into it ({e}); it starts the \
             next time you run owl."
        )),
    }
}

/// Carry on in the freshly installed lumo, with the same arguments. Only returns on Windows,
/// where the update takes effect next time, or if the restart failed.
fn restart(exe: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env(RESTARTED, "1")
            .exec();
        Err(err.into())
    }
    #[cfg(not(unix))]
    {
        let _ = exe;
        Ok(())
    }
}

fn old_path(exe: &Path) -> PathBuf {
    exe.with_extension("old.exe")
}

/// Swap the new binary in. The running one keeps working: on Unix it's unlinked but still open,
/// and Windows allows renaming (not deleting) a running executable, so it's moved aside first.
pub(crate) fn replace(new: &Path, exe: &Path) -> Result<()> {
    if cfg!(windows) {
        let old = old_path(exe);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old).context("couldn't move the running owl aside")?;
        if let Err(e) = std::fs::rename(new, exe) {
            let _ = std::fs::rename(&old, exe);
            return Err(e).context("couldn't put the new owl in place");
        }
    } else {
        std::fs::rename(new, exe).context("couldn't put the new owl in place")?;
    }
    Ok(())
}

/// The binary a Windows update moved aside, deletable once that lumo has exited.
pub(crate) fn cleanup_old(exe: &Path) {
    if cfg!(windows) {
        let _ = std::fs::remove_file(old_path(exe));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_policy_comes_from_config_and_defaults_to_asking() {
        // `LUMO_NO_UPDATE_CHECK` switches the check off whatever the config says, so the test
        // takes the environment lock and clears it, then puts back what it found.
        let _env = crate::TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let before = std::env::var_os("LUMO_NO_UPDATE_CHECK");
        // SAFETY: tests that change the environment hold TEST_ENV.
        unsafe { std::env::remove_var("LUMO_NO_UPDATE_CHECK") };
        let home = tempfile::tempdir().unwrap();
        assert_eq!(policy(home.path()), Policy::Ask, "no config.json");
        for (config, want) in [
            (r#"{"model":"lumo-max"}"#, Policy::Ask),
            (r#"{"updates":"auto"}"#, Policy::Auto),
            (r#"{"updates":"off"}"#, Policy::Off),
            (r#"{"updates":"ask"}"#, Policy::Ask),
            (r#"{"updates":"sometimes"}"#, Policy::Ask),
            ("{not json", Policy::Ask),
        ] {
            std::fs::write(home.path().join("config.json"), config).unwrap();
            assert_eq!(policy(home.path()), want, "{config}");
        }
        // The environment variable wins over the config.
        std::fs::write(home.path().join("config.json"), r#"{"updates":"auto"}"#).unwrap();
        // SAFETY: as above.
        unsafe { std::env::set_var("LUMO_NO_UPDATE_CHECK", "1") };
        assert_eq!(policy(home.path()), Policy::Off, "LUMO_NO_UPDATE_CHECK");
        match before {
            // SAFETY: as above.
            Some(v) => unsafe { std::env::set_var("LUMO_NO_UPDATE_CHECK", v) },
            None => unsafe { std::env::remove_var("LUMO_NO_UPDATE_CHECK") },
        }
    }

    #[test]
    fn offers_a_newer_release_unless_skipped_and_checks_daily() {
        let home = tempfile::tempdir().unwrap();
        let state = State::load(home.path());
        assert_eq!(state, State::default());
        assert!(state.due(lumo_core::now_ms()));
        assert_eq!(state.offer(), None);

        State::remember(home.path(), "999.0.0");
        let mut state = State::load(home.path());
        assert_eq!(state.offer(), Some("999.0.0"));
        assert!(!state.due(lumo_core::now_ms()));
        assert!(state.due(state.checked_ms + CHECK_EVERY_MS));

        state.skipped = Some("999.0.0".into());
        state.save(home.path());
        assert_eq!(State::load(home.path()).offer(), None);
        // A release after the skipped one is offered again, and remembering keeps the skip.
        State::remember(home.path(), "999.0.1");
        let state = State::load(home.path());
        assert_eq!(state.offer(), Some("999.0.1"));
        assert_eq!(state.skipped.as_deref(), Some("999.0.0"));

        State::remember(home.path(), CURRENT);
        assert_eq!(
            State::load(home.path()).offer(),
            None,
            "already on the latest"
        );
    }

    fn signed(text: &str, seed: u8) -> ([u8; 32], Vec<u8>) {
        use ed25519_dalek::Signer;
        let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        (
            key.verifying_key().to_bytes(),
            key.sign(text.as_bytes()).to_bytes().to_vec(),
        )
    }

    const GOOD: &str = "lumo-code release v1\nversion 0.9.0\n\
        aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  lumo-aarch64-apple-darwin.tar.gz\n\
        BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB  lumo-x86_64-pc-windows-msvc.zip\n";

    #[test]
    fn a_signed_manifest_gives_the_version_and_hashes() {
        let (key, sig) = signed(GOOD, 1);
        let m = Manifest::verify(&key, GOOD.as_bytes(), &sig).unwrap();
        assert_eq!(m.version, "0.9.0");
        assert_eq!(m.sums["lumo-aarch64-apple-darwin.tar.gz"], "a".repeat(64));
        assert_eq!(
            m.sums["lumo-x86_64-pc-windows-msvc.zip"],
            "b".repeat(64),
            "hashes are compared lowercase"
        );
    }

    #[test]
    fn refuses_a_manifest_the_release_key_did_not_sign() {
        let (key, sig) = signed(GOOD, 1);
        // Another key: whoever serves the files can sign with their own.
        let (_, other) = signed(GOOD, 2);
        assert!(Manifest::verify(&key, GOOD.as_bytes(), &other).is_err());
        // Same signature, changed hash or version.
        let tampered = GOOD.replace("aaaa", "cccc");
        assert!(Manifest::verify(&key, tampered.as_bytes(), &sig).is_err());
        let bumped = GOOD.replace("0.9.0", "99.0.0");
        assert!(Manifest::verify(&key, bumped.as_bytes(), &sig).is_err());
        // No signature, or a truncated one.
        assert!(Manifest::verify(&key, GOOD.as_bytes(), b"").is_err());
        assert!(Manifest::verify(&key, GOOD.as_bytes(), &sig[..63]).is_err());
        // Validly signed, but not a release manifest.
        let other_text = "version 99.0.0\n";
        let (key2, sig2) = signed(other_text, 1);
        assert!(Manifest::verify(&key2, other_text.as_bytes(), &sig2).is_err());
        let bad_version = "lumo-code release v1\nversion latest\n";
        let (key3, sig3) = signed(bad_version, 1);
        assert!(Manifest::verify(&key3, bad_version.as_bytes(), &sig3).is_err());
    }

    #[test]
    fn the_built_in_release_key_is_a_valid_point() {
        assert!(ed25519_dalek::VerifyingKey::from_bytes(&RELEASE_KEY).is_ok());
    }

    #[test]
    fn goes_back_to_an_older_release_only_when_named_and_forced() {
        // An old, validly signed manifest served again in latest/ installs nothing.
        assert!(refuse_downgrade("0.4.0", "0.5.0", false, false).is_err());
        assert!(refuse_downgrade("0.4.0", "0.5.0", false, true).is_err());
        assert!(refuse_downgrade("0.4.0", "0.5.0", true, false).is_err());
        assert!(refuse_downgrade("0.4.0", "0.5.0", true, true).is_ok());
        assert!(
            refuse_downgrade("0.5.0", "0.5.0", true, false).is_ok(),
            "reinstall"
        );
        assert!(refuse_downgrade("0.6.0", "0.5.0", false, false).is_ok());
        assert!(!strictly_newer("garbage", "0.5.0"));
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("v1.0.0", "0.9.0"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("0.2.0-rc.1", "0.2.0"));
    }

    #[test]
    fn names_the_archive_for_each_platform() {
        assert_eq!(
            archive_name("x86_64-pc-windows-msvc"),
            "lumo-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(
            archive_name("aarch64-apple-darwin"),
            "lumo-aarch64-apple-darwin.tar.gz"
        );
        assert!(!release_target().contains("-linux-gnu"));
    }

    #[test]
    fn names_a_source_build_by_its_commit() {
        assert_eq!(built_from(""), Built::Ci);
        assert_eq!(
            built_from("a8488d8"),
            Built::Source("a8488d8".into()),
            "trims and keeps the SHA"
        );
        assert!(revision_differs("abc1234", "def5678"));
        assert!(!revision_differs("abc1234 ", " abc1234"));
        assert!(
            !revision_differs("", "abc1234"),
            "an unknown HEAD is no reason to rebuild"
        );
    }

    #[test]
    fn downloads_from_the_gitlab_dist_job() {
        assert_eq!(
            artifact_url("main", "VERSION"),
            "https://gitlab.protontech.ch/api/v4/projects/lumo%2Flumo-code/jobs/artifacts/main/raw/dist/VERSION?job=dist"
        );
    }

    #[test]
    fn main_is_on_pages_and_another_ref_needs_gitlab() {
        // LUMO_REF=main is Pages, which needs no token, whatever the environment says.
        let pages = Source::pages();
        // Spelled out rather than built from PAGES: the `pages` job publishes into download/, and a
        // URL derived from the constant agrees with the constant whatever the constant says.
        assert_eq!(
            pages.url("VERSION"),
            "https://lumo-code-8406bf.gitlab-pages.protontech.ch/download/VERSION"
        );
        assert_eq!(pages.describe(), PAGES);
        assert!(pages.token.is_none());
        // A ref other than main is the CI builds, which need a token. None is set here, so it
        // fails with the token hint rather than quietly serving main's build.
        let err = (Source::ci_with(Some("v0.2.0".into()), None).err().unwrap()).to_string();
        assert!(err.contains("v0.2.0"), "{err}");
        assert!(err.contains("read_api"), "{err}");
    }

    #[test]
    fn releases_keep_each_version_in_its_folder_and_the_newest_in_latest() {
        let latest = Source::releases("https://lumo.protondownload.com/code/", None);
        assert_eq!(
            latest.url("VERSION"),
            "https://lumo.protondownload.com/code/latest/VERSION"
        );
        assert_eq!(
            latest.at("0.5.14").url("lumo-x86_64-pc-windows-msvc.zip"),
            "https://lumo.protondownload.com/code/0.5.14/lumo-x86_64-pc-windows-msvc.zip",
            "the archive comes from the folder VERSION named, which a release in progress can't change"
        );
        let pinned = Source::releases("https://lumo.protondownload.com/code", Some("0.2.0"));
        assert_eq!(
            pinned.url("lumo-aarch64-apple-darwin.tar.gz"),
            "https://lumo.protondownload.com/code/0.2.0/lumo-aarch64-apple-darwin.tar.gz"
        );
        assert!(pinned.token.is_none());
    }

    #[test]
    fn leaves_package_managers_in_charge_of_their_installs() {
        for p in [
            "/opt/homebrew/Cellar/lumo/0.1.0/bin/lumo",
            "/home/u/.linuxbrew/bin/lumo",
            "/Users/u/.cargo/bin/lumo",
            "/Users/u/lumo-code/target/release/lumo",
            "/Users/u/lumo-code/target/x86_64-apple-darwin/release/lumo",
            "/tmp/cargo-target/debug/lumo",
            // The deb and rpm destination. Overwriting it by hand desynchronises the package
            // database, and README.packaging tells the user not to.
            "/usr/bin/lumo",
            // usrmerge: /bin is a symlink into /usr, so this is the same file reached without
            // canonicalization.
            "/bin/lumo",
        ] {
            assert!(managed_by(Path::new(p)).is_some(), "{p}");
        }
        assert!(managed_by(Path::new("/Users/u/.local/bin/lumo")).is_none());
        // The package rule compares whole path components, so a mere prefix of the destination
        // is not protected: starts_with("/usr/bin") would wrongly claim /usr/bin-x.
        assert!(managed_by(Path::new("/usr/bin-x/lumo")).is_none());
        // /usr/local is where operators build their own. Refusing there would block updates on
        // machines that never installed a package.
        assert!(managed_by(Path::new("/usr/local/bin/lumo")).is_none());
        assert!(
            managed_by(Path::new(
                r"C:\Users\u\AppData\Local\Programs\lumo\lumo.exe"
            ))
            .is_none()
        );
    }

    #[test]
    fn names_the_install_method_in_one_word() {
        for (p, kind) in [
            ("/opt/homebrew/Cellar/lumo/0.1.0/bin/lumo", "brew"),
            ("/Users/u/.cargo/bin/lumo", "cargo"),
            ("/nix/store/abc-lumo-0.5.9/bin/lumo", "nix"),
            ("/Users/u/lumo-code/target/release/lumo", "source"),
            ("/usr/bin/lumo", "package"),
            ("/usr/local/bin/lumo", "script"),
            ("/Users/u/.local/bin/lumo", "script"),
            (r"C:\Users\u\AppData\Local\Programs\lumo\lumo.exe", "script"),
        ] {
            assert_eq!(install_kind(Path::new(p)), kind, "{p}");
        }
    }
}
