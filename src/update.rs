//! Updates: looks for a newer release, says what is new in it, downloads it
//! and puts it in place of this one.
//!
//! Every release carries an `update.json` ([`Signed`]) naming its version,
//! its files and their SHA-256, signed with a key only the release build
//! has. Nothing is installed that this file doesn't vouch for, so neither a
//! broken download nor a tampered release page can replace Quire.
//!
//! Looking happens once a day, unless turned off (Help ▸ Check for Updates
//! Automatically), and sends nothing about the user or their files.
//! Downloading waits for the user to agree. Copies Quire can't replace by
//! itself (built from source, or in a folder it may not write to) get a link
//! to the download page instead.

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ripplet::command::CommandResult;
use ripplet::gpui::FontWeight;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::doc::Workspace;
use crate::help;
use crate::view::use_theme;

/// Where releases are.
const RELEASES: &str = "https://github.com/irah02/quire/releases";
/// The public half of the key that signs releases.
const KEY: [u8; 32] = [
    0xcb, 0x88, 0x37, 0xcd, 0x69, 0x02, 0xca, 0xd1, 0xe5, 0x1d, 0xa5, 0x96, 0xa8, 0xf9, 0x87, 0x51, 0x4c,
    0xb2, 0x1a, 0xe6, 0xc9, 0x06, 0x28, 0x20, 0x45, 0xb2, 0x6c, 0xba, 0x34, 0xc9, 0x4a, 0x20,
];
/// How often to look by itself.
const EVERY: u64 = 24 * 60 * 60;
/// The most `update.json` can be.
const LARGEST_NEWS: u64 = 1 << 20;
/// The most a release file can be.
const LARGEST_FILE: u64 = 1 << 30;

/// The file as published: `signed` is the text of a [`Release`].
#[derive(Deserialize, Serialize)]
struct Signed {
    signed: String,
    /// Ed25519 over `signed`'s bytes, in hexadecimal.
    signature: String,
}

/// A release, as its `update.json` describes it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Release {
    version: String,
    /// What's new, as in CHANGELOG.md.
    notes: String,
    files: Vec<ReleaseFile>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
struct ReleaseFile {
    /// `linux-x86_64`, `windows-x86_64` or `macos-aarch64`.
    system: String,
    name: String,
    size: u64,
    /// In hexadecimal.
    sha256: String,
}

impl Release {
    fn file(&self) -> Option<&ReleaseFile> {
        let system = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        self.files.iter().find(|f| f.system == system)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    Idle,
    Checking,
    /// There is a newer release.
    Found(Arc<Release>),
    /// How much of it is here.
    Downloading(Arc<Release>, f32),
    /// It is in place: the next start is the new version.
    Installed(Arc<Release>),
}

impl Phase {
    fn release(&self) -> Option<&Arc<Release>> {
        match self {
            Phase::Found(r) | Phase::Downloading(r, _) | Phase::Installed(r) => Some(r),
            Phase::Idle | Phase::Checking => None,
        }
    }
}

#[derive(Clone, Copy)]
struct State {
    phase: Signal<Phase>,
    open: Signal<bool>,
    news_open: Signal<bool>,
    /// Look once a day.
    auto: Signal<bool>,
    /// When it last looked, in Unix seconds.
    looked: Signal<u64>,
    /// The version the user doesn't want to hear about.
    skipped: Signal<String>,
}

thread_local! {
    static STATE: Cell<Option<State>> = const { Cell::new(None) };
    static STOP: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Call once in the app's root component setup.
pub fn init() {
    let state = State {
        phase: signal(Phase::Idle),
        open: signal(false),
        news_open: signal(false),
        auto: persisted("update_auto", true),
        looked: persisted("update_looked", 0u64),
        skipped: persisted("update_skipped", String::new()),
    };
    STATE.set(Some(state));
    let ran: Signal<String> = persisted("update_ran", String::new());
    let before = ran.get_untracked();
    if newer(help::version(), &before) {
        // Updated since the last start: say what that brought.
        state.news_open.set(!driven());
    }
    if before != help::version() {
        ran.set(help::version().to_string());
    }
    if cfg!(test) || driven() {
        return;
    }
    if let Ok(install) = Install::find() {
        std::thread::spawn(move || install.tidy());
    }
    spawn_local(async move {
        // Not while the first file is still opening.
        sleep(Duration::from_secs(4)).await;
        loop {
            let due = now().abs_diff(state.looked.get_untracked()) >= EVERY;
            if due && state.auto.get_untracked() && state.phase.get_untracked() == Phase::Idle {
                look(state, false);
            }
            sleep(Duration::from_secs(60 * 60)).await;
        }
    })
    .detach();
}

/// Whether an agent or script runs this Quire: it isn't asked anything, and
/// doesn't go online by itself.
fn driven() -> bool {
    std::env::args().any(|a| matches!(a.as_str(), "--run" | "--mcp" | "--json"))
}

// ---- Versions and signatures ----------------------------------------------

fn parse(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.trim().split('.').map(|p| p.parse().ok());
    let v = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(v)
}

/// Whether `a` is a later version than `b`. Never for something else than
/// three numbers.
fn newer(a: &str, b: &str) -> bool {
    matches!((parse(a), parse(b)), (Some(a), Some(b)) if a > b)
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    (text.len().is_multiple_of(2) && text.bytes().all(|b| b.is_ascii_hexdigit())).then(|| {
        (0..text.len()).step_by(2).filter_map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
    })
}

/// Reads an `update.json`, which must be signed with `key`.
fn read_release(bytes: &[u8], key: &[u8; 32]) -> Result<Release, String> {
    let bad = |_| "The update information can't be read".to_string();
    let signed: Signed = serde_json::from_slice(bytes).map_err(|e| bad(e.to_string()))?;
    let key = ed25519_dalek::VerifyingKey::from_bytes(key).map_err(|e| e.to_string())?;
    let signature = from_hex(&signed.signature)
        .and_then(|s| ed25519_dalek::Signature::from_slice(&s).ok())
        .ok_or("The update's signature can't be read")?;
    key.verify_strict(signed.signed.as_bytes(), &signature)
        .map_err(|_| "The update isn't signed by Quire's makers, so it was ignored")?;
    let release: Release = serde_json::from_str(&signed.signed).map_err(|e| bad(e.to_string()))?;
    // They become part of an address and a file name.
    let plain = |n: &str| n.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if parse(&release.version).is_none() || !release.files.iter().all(|f| plain(&f.name)) {
        return Err(bad(String::new()));
    }
    Ok(release)
}

// ---- Going online ---------------------------------------------------------

fn agent() -> ureq::Agent {
    // Deprecated for lacking post-quantum key exchange; the other provider
    // needs a C toolchain with assembler on every system we build on, and
    // what is fetched is public and signed.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    ureq::Agent::config_builder()
        .https_only(true)
        .user_agent(format!("Quire/{}", help::version()))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        // Plenty for a slow line, but not forever.
        .timeout_recv_body(Some(Duration::from_secs(60 * 60)))
        .tls_config(ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(provider).build())
        .build()
        .new_agent()
}

fn get(address: &str) -> Result<ureq::Body, String> {
    crate::outside_the_app()?;
    match agent().get(address).call() {
        Ok(response) => Ok(response.into_body()),
        Err(ureq::Error::StatusCode(404)) => Err("There is no update information yet".to_string()),
        Err(ureq::Error::StatusCode(code)) => Err(format!("The download server answered with error {code}")),
        Err(e) => Err(format!("Couldn't reach the download server: {e}")),
    }
}

/// The newest release, if that is newer than this one.
fn latest() -> Result<Option<Release>, String> {
    let bytes = get(&format!("{RELEASES}/latest/download/update.json"))?
        .with_config()
        .limit(LARGEST_NEWS)
        .read_to_vec()
        .map_err(|e| format!("Couldn't read the update information: {e}"))?;
    let release = read_release(&bytes, &KEY)?;
    Ok(newer(&release.version, help::version()).then_some(release))
}

fn look(state: State, asked: bool) {
    if !matches!(state.phase.get_untracked(), Phase::Idle | Phase::Found(_)) {
        return;
    }
    if let Err(error) = crate::outside_the_app() {
        return found(state, Err(error), asked);
    }
    state.phase.set(Phase::Checking);
    let done = channel(move |result: Result<Option<Release>, String>| {
        found(state, result, asked);
    });
    std::thread::spawn(move || done.send(latest()));
}

fn found(state: State, result: Result<Option<Release>, String>, asked: bool) {
    state.phase.set(Phase::Idle);
    // Offline in the morning shouldn't mean waiting a day: only an answer
    // counts.
    if result.is_ok() {
        state.looked.set(now());
    }
    match result {
        Ok(Some(release)) => {
            if asked || state.skipped.get_untracked() != release.version {
                state.phase.set(Phase::Found(Arc::new(release)));
                if asked {
                    state.open.set(true);
                }
            }
        }
        Ok(None) if asked => {
            toast::success(format!("Quire {} is the newest version", help::version()));
        }
        Err(error) if asked => {
            toast::error(error);
        }
        _ => {}
    }
}

/// Copies `from` to `to`, which must turn out to be exactly `file`.
fn receive(
    mut from: impl Read,
    to: &Path,
    file: &ReleaseFile,
    mut progress: impl FnMut(f32) -> bool,
) -> Result<(), String> {
    use std::io::Write;
    if file.size > LARGEST_FILE {
        return Err("The update is too large".to_string());
    }
    let mut out = std::fs::File::create(to).map_err(|e| format!("Couldn't write {}: {e}", to.display()))?;
    let (mut hash, mut have, mut buffer) = (Sha256::new(), 0u64, vec![0u8; 1 << 16]);
    loop {
        let n = from.read(&mut buffer).map_err(|e| format!("The download stopped: {e}"))?;
        if n == 0 {
            break;
        }
        have += n as u64;
        if have > file.size {
            break;
        }
        hash.update(&buffer[..n]);
        out.write_all(&buffer[..n]).map_err(|e| format!("Couldn't write {}: {e}", to.display()))?;
        if !progress(have as f32 / file.size.max(1) as f32) {
            return Err(crate::jobs::CANCELLED.to_string());
        }
    }
    out.sync_all().map_err(|e| format!("Couldn't write {}: {e}", to.display()))?;
    let right = from_hex(&file.sha256).is_some_and(|want| want == hash.finalize().as_slice());
    if have != file.size || !right {
        return Err("The download is damaged. Nothing was changed; please try again".to_string());
    }
    Ok(())
}

// ---- Putting it in place --------------------------------------------------

/// What is replaced: this copy of Quire, if it can be.
#[derive(Clone, Debug, PartialEq)]
enum Install {
    AppImage(PathBuf),
    /// `quire.exe`, wherever it was unpacked.
    Exe(PathBuf),
    /// `Quire.app`.
    Bundle(PathBuf),
}

impl Install {
    /// This copy, or why it can't be replaced.
    fn find() -> Result<Install, String> {
        let exe = std::env::current_exe().map_err(|e| format!("Couldn't tell where Quire is: {e}"))?;
        let variable = |name| std::env::var_os(name).map(PathBuf::from);
        Install::of(std::env::consts::OS, &exe, variable("APPIMAGE"), variable("APPDIR"))
    }

    fn of(
        system: &str,
        exe: &Path,
        appimage: Option<PathBuf>,
        appdir: Option<PathBuf>,
    ) -> Result<Install, String> {
        let built_here = exe.ancestors().any(|d| d.join(".cargo-lock").exists());
        let elsewhere = || "This copy was built from source or installed another way".to_string();
        if built_here {
            return Err(elsewhere());
        }
        let install = match system {
            // Both are inherited by programs started from another AppImage:
            // only ours holds this program.
            "linux" => match (appimage, appdir) {
                (Some(image), Some(dir)) if exe.starts_with(&dir) && image.is_file() => {
                    Install::AppImage(image)
                }
                _ => return Err(elsewhere()),
            },
            "windows" => Install::Exe(exe.to_path_buf()),
            "macos" => {
                let bundle = exe.ancestors().find(|a| a.extension().is_some_and(|e| e == "app"));
                let bundle = bundle.ok_or_else(elsewhere)?;
                if bundle.to_string_lossy().contains("/AppTranslocation/") {
                    return Err("Move Quire to your Applications folder first".to_string());
                }
                Install::Bundle(bundle.to_path_buf())
            }
            _ => return Err(elsewhere()),
        };
        // Whether it may write there, before downloading.
        let probe = install.beside("probe");
        std::fs::create_dir(&probe)
            .and_then(|()| std::fs::remove_dir(&probe))
            .map_err(|_| format!("Quire may not change files in {}", install.folder().display()))?;
        Ok(install)
    }

    fn path(&self) -> &Path {
        match self {
            Install::AppImage(p) | Install::Exe(p) | Install::Bundle(p) => p,
        }
    }

    fn folder(&self) -> &Path {
        self.path().parent().unwrap_or(Path::new("."))
    }

    /// A hidden neighbour, on the same disk, so that it can be moved over.
    fn beside(&self, what: &str) -> PathBuf {
        let name = self.path().file_name().unwrap_or_default().to_string_lossy();
        self.folder().join(format!(".{name}.{what}"))
    }

    /// Removes what an earlier update left.
    fn tidy(&self) {
        // Another Quire may be updating right now: they are its files.
        let Ok(_alone) = alone() else { return };
        for what in ["old", "new"] {
            remove(&self.beside(what));
        }
        // Downloads that a crash left; a young one may be under way.
        let start = self.beside("download").file_name().unwrap_or_default().to_string_lossy().into_owned();
        for entry in std::fs::read_dir(self.folder()).into_iter().flatten().flatten() {
            let age = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if entry.file_name().to_string_lossy().starts_with(&start)
                && age.is_some_and(|a| a.as_secs() > EVERY)
            {
                remove(&entry.path());
            }
        }
    }

    /// Replaces this copy with the downloaded release file. The old one is
    /// only gone once the new one is there.
    fn replace_with(&self, download: &Path) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("Couldn't install the update: {e}");
        let (new, old) = (self.beside("new"), self.beside("old"));
        remove(&new);
        match self {
            Install::AppImage(image) => {
                std::fs::rename(download, &new).map_err(failed)?;
                let rights = std::fs::metadata(image).map_err(failed)?.permissions();
                std::fs::set_permissions(&new, rights).map_err(failed)?;
                // Replaced in one step; the running one keeps its file.
                return std::fs::rename(&new, image).map_err(failed);
            }
            Install::Exe(_) => unpack_exe(download, &new)?,
            Install::Bundle(_) => unpack_bundle(download, &new)?,
        }
        remove(&old);
        // A running program can't be overwritten on Windows, but moved.
        std::fs::rename(self.path(), &old).map_err(failed)?;
        if let Err(error) = std::fs::rename(&new, self.path()) {
            let _ = std::fs::rename(&old, self.path());
            return Err(failed(error));
        }
        remove(download);
        // On Windows the running program stays until the next start.
        remove(&old);
        Ok(())
    }

    /// Starts it again with these files.
    fn start(&self, files: &[PathBuf]) -> std::io::Result<()> {
        let mut command = match self {
            Install::Bundle(app) => {
                let mut command = std::process::Command::new("open");
                command.arg("-n").arg(app).arg("--args");
                command
            }
            Install::AppImage(path) | Install::Exe(path) => std::process::Command::new(path),
        };
        // The old AppImage's own.
        for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
            command.env_remove(name);
        }
        command.args(files).current_dir(self.folder()).spawn().map(|_| ())
    }
}

/// Held while files are put in place: two copies of Quire must not do so at
/// once. Released when dropped, also by a crash.
fn alone() -> Result<std::fs::File, String> {
    let folder = crate::data_dir().ok_or("There is no folder for Quire's own files")?;
    let failed = |e: std::io::Error| format!("Couldn't prepare the update: {e}");
    std::fs::create_dir_all(&folder).map_err(failed)?;
    let file = std::fs::File::create(folder.join("update.lock")).map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err("Quire is already being updated".to_string()),
        Err(std::fs::TryLockError::Error(e)) => Err(failed(e)),
    }
}

fn remove(path: &Path) {
    let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
}

/// Takes `quire.exe` out of the Windows download.
fn unpack_exe(download: &Path, to: &Path) -> Result<(), String> {
    let failed = |e: String| format!("Couldn't unpack the update: {e}");
    let file = std::fs::File::open(download).map_err(|e| failed(e.to_string()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| failed(e.to_string()))?;
    let mut exe = archive.by_name("quire.exe").map_err(|e| failed(e.to_string()))?;
    let mut out = std::fs::File::create(to).map_err(|e| failed(e.to_string()))?;
    std::io::copy(&mut exe, &mut out).map_err(|e| failed(e.to_string()))?;
    out.sync_all().map_err(|e| failed(e.to_string()))
}

/// Takes `Quire.app` out of the macOS download, with macOS's own tool: it
/// keeps the links and rights the signature covers, which is checked.
fn unpack_bundle(download: &Path, to: &Path) -> Result<(), String> {
    let run = |program: &str, args: &[&std::ffi::OsStr]| {
        let done = std::process::Command::new(program).args(args).output().map_err(|e| e.to_string())?;
        if done.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&done.stderr).into_owned()) }
    };
    let folder = to.with_extension("unpacked");
    remove(&folder);
    let app = folder.join("Quire.app");
    let result = run("ditto", &["-x".as_ref(), "-k".as_ref(), download.as_ref(), folder.as_ref()])
        .and_then(|()| run("codesign", &["--verify".as_ref(), "--deep".as_ref(), app.as_ref()]))
        .and_then(|()| std::fs::rename(&app, to).map_err(|e| e.to_string()));
    remove(&folder);
    result.map_err(|e| format!("Couldn't unpack the update: {}", e.trim()))
}

/// [`Install::find`] for showing: asked of the disk once, not at every redraw.
fn can_update() -> Result<Install, String> {
    static FOUND: std::sync::OnceLock<Result<Install, String>> = std::sync::OnceLock::new();
    FOUND.get_or_init(Install::find).clone()
}

fn install(state: State) {
    let Phase::Found(release) = state.phase.get_untracked() else { return };
    let ready = Install::find().and_then(|i| {
        release.file().cloned().map(|f| (i, f)).ok_or("There is no build for this system".into())
    });
    let (install, file) = match ready {
        Ok(ready) => ready,
        Err(error) => {
            toast::error(error);
            return;
        }
    };
    state.phase.set(Phase::Downloading(release.clone(), 0.));
    let stop = Arc::new(AtomicBool::new(false));
    STOP.with(|s| *s.borrow_mut() = Some(stop.clone()));
    let of = release.clone();
    let halted = stop.clone();
    let progress = channel(move |done: f32| {
        if !halted.load(Ordering::Relaxed) && matches!(state.phase.get_untracked(), Phase::Downloading(..)) {
            state.phase.set(Phase::Downloading(of.clone(), done));
        }
    });
    let address = format!("{RELEASES}/download/v{}/{}", release.version, file.name);
    let stopped = stop.clone();
    let done = channel(move |result: Result<(), String>| {
        // Stopped by the user, who has moved on; unless it was done by then.
        if result.is_ok() || !stopped.load(Ordering::Relaxed) {
            installed(state, release.clone(), result);
        }
    });
    std::thread::spawn(move || {
        // Its own file: a stopped download may still be waiting for the
        // server, and another Quire may be downloading too.
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let download = install.beside(&format!("download-{}-{count}", std::process::id()));
        let result = get(&address).and_then(|body| {
            let mut told = 0.;
            let body = body.into_with_config().limit(LARGEST_FILE).reader();
            receive(body, &download, &file, |part| {
                if part - told >= 0.01 {
                    told = part;
                    progress.send(part);
                }
                !stop.load(Ordering::Relaxed)
            })?;
            let _alone = alone()?;
            install.replace_with(&download)
        });
        if result.is_err() {
            remove(&download);
        }
        done.send(result);
    });
}

fn installed(state: State, release: Arc<Release>, result: Result<(), String>) {
    match result {
        Ok(()) => state.phase.set(Phase::Installed(release)),
        Err(error) => {
            state.phase.set(Phase::Found(release));
            toast::error(error);
        }
    }
}

/// Starts Quire again, with the files that were open. Call when quitting,
/// once everything is saved.
pub fn start_again(files: &[PathBuf]) {
    if crate::outside_the_app().is_err() {
        return;
    }
    if let Err(error) = Install::find().and_then(|i| i.start(files).map_err(|e| e.to_string())) {
        eprintln!("quire: couldn't start again: {error}");
    }
}

// ---- Drawing --------------------------------------------------------------

/// The part of `changelog` about `version`, without its heading.
fn section<'a>(changelog: &'a str, version: &str) -> Option<&'a str> {
    let mut found = None;
    let mut at = 0;
    for line in changelog.split_inclusive('\n') {
        if let Some(heading) = line.strip_prefix("## ") {
            if let Some(from) = found {
                return Some(changelog[from..at].trim());
            }
            if heading.split_whitespace().next() == Some(version) {
                found = Some(at + line.len());
            }
        }
        at += line.len();
    }
    found.map(|from| changelog[from..].trim())
}

/// What this version brought.
fn news() -> &'static str {
    section(include_str!("../CHANGELOG.md"), help::version()).unwrap_or("")
}

/// Splits `**bold**` parts from the rest; every second piece is bold.
fn pieces(text: &str) -> Vec<(String, bool)> {
    let parts = text.replace('`', "");
    let parts = parts.split("**").enumerate();
    parts.filter(|(_, p)| !p.is_empty()).map(|(i, p)| (p.to_string(), i % 2 == 1)).collect()
}

/// Release notes: headings, paragraphs and lists, as in CHANGELOG.md.
fn notes(text: &str) -> impl IntoElement {
    let t = use_theme();
    // Lines that continue an item or paragraph belong to it.
    let mut blocks: Vec<String> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        let trimmed = line.trim();
        let starts = trimmed.starts_with("- ") || trimmed.starts_with('#');
        match blocks.last_mut().filter(|_| open && !starts && !trimmed.is_empty()) {
            Some(last) => {
                last.push(' ');
                last.push_str(trimmed);
            }
            None if !trimmed.is_empty() => blocks.push(trimmed.to_string()),
            None => {}
        }
        open = !trimmed.is_empty() && !trimmed.starts_with('#');
    }
    let line = |text: &str| {
        let mut plain = String::new();
        let mut bold = Vec::new();
        for (piece, strong) in pieces(text) {
            let from = plain.len();
            plain.push_str(&piece);
            if strong {
                bold.push((from..plain.len(), ripplet::gpui::HighlightStyle::from(FontWeight::SEMIBOLD)));
            }
        }
        ripplet::gpui::StyledText::new(plain).with_highlights(bold)
    };
    let block = move |text: &String| {
        if text.starts_with('#') {
            let heading = text.trim_start_matches('#').trim();
            return div().pt_1().font_weight(FontWeight::SEMIBOLD).child(line(heading));
        }
        match text.strip_prefix("- ") {
            Some(item) => div()
                .flex()
                .gap_2()
                .child(div().flex_none().text_color(t.muted).child("•"))
                .child(div().flex_1().min_w_0().child(line(item))),
            None => div().child(line(text)),
        }
    };
    div()
        .id("update-notes")
        .debug_selector(|| "update-notes".into())
        .max_h(px(360.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_2()
        .text_size(t.scaled(13.))
        .line_height(t.scaled(19.))
        .children(blocks.iter().map(block))
}

/// In the title bar, while there is an update.
pub fn badge() -> AnyElement {
    let nothing = || div().into_any_element();
    let Some(state) = STATE.get() else { return nothing() };
    let t = use_theme();
    let label = match state.phase.get() {
        Phase::Idle | Phase::Checking => return nothing(),
        Phase::Found(release) => format!("Update to {}", release.version),
        Phase::Downloading(_, part) => format!("Updating… {:.0}%", part * 100.),
        Phase::Installed(_) => "Restart to update".to_string(),
    };
    div()
        .id("update-badge")
        .debug_selector(|| "update-badge".into())
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .h(px(24.))
        .px_2()
        .rounded_full()
        .bg(t.accent.opacity(0.16))
        .text_color(t.accent)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |s| s.bg(t.accent.opacity(0.26)))
        .on_click(move |_, _, _| state.open.set(true))
        .child(icon(Icon::Download).size(px(12.)))
        .child(label)
        .into_any_element()
}

pub fn dialogs(ws: Workspace) -> AnyElement {
    let Some(state) = STATE.get() else { return div().into_any_element() };
    let title = match state.phase.get().release() {
        Some(release) => format!("Quire {}", release.version),
        None => "Update".to_string(),
    };
    div()
        .child(modal(state.open, title, move || body(ws, state)))
        .child(modal(state.news_open, format!("What's New in Quire {}", help::version()), move || {
            div().w(px(500.)).flex().flex_col().gap_3().child(notes(news())).child(
                div().flex().justify_end().child(
                    button("news-close", "Close", Variant::Primary)
                        .on_click(move |_, _, _| state.news_open.set(false)),
                ),
            )
        }))
        .into_any_element()
}

fn body(ws: Workspace, state: State) -> AnyElement {
    let t = use_theme();
    let phase = state.phase.get();
    let Some(release) = phase.release().cloned() else {
        return div().w(px(500.)).child("Quire is up to date.").into_any_element();
    };
    let muted = |text: String| div().text_size(t.scaled(12.)).text_color(t.muted).child(text);
    let buttons = div().flex().justify_end().gap_2();
    let later = |label: &'static str| {
        button("update-later", label, Variant::Ghost).on_click(move |_, _, _| state.open.set(false))
    };
    let (status, buttons) = match &phase {
        Phase::Downloading(_, part) => (
            div()
                .h(px(8.))
                .w_full()
                .rounded_full()
                .bg(t.border)
                .overflow_hidden()
                .child(div().h_full().w(ripplet::gpui::relative(part.clamp(0., 1.))).bg(t.accent)),
            buttons
                .child(button("update-stop", "Cancel", Variant::Ghost).on_click(move |_, _, _| {
                    STOP.with(|s| s.borrow().iter().for_each(|s| s.store(true, Ordering::Relaxed)));
                    // At once, even if the server has gone quiet.
                    if let Phase::Downloading(release, _) = state.phase.get_untracked() {
                        state.phase.set(Phase::Found(release));
                    }
                }))
                .child(later("Keep Working")),
        ),
        Phase::Installed(_) => (
            muted("Installed. Restart when it suits you: your files open again where you were.".into()),
            buttons.child(later("Later")).child(
                button("update-restart", "Restart Now", Variant::Primary)
                    .on_click(move |_, _, _| restart(ws, state)),
            ),
        ),
        _ => {
            let skip = {
                let version = release.version.clone();
                button("update-skip", "Skip This Version", Variant::Ghost).on_click(move |_, _, _| {
                    state.skipped.set(version.clone());
                    state.open.set(false);
                    state.phase.set(Phase::Idle);
                })
            };
            let buttons = buttons.child(skip).child(later("Later"));
            match (can_update(), release.file()) {
                (Ok(_), Some(file)) => (
                    muted(format!(
                        "You have {}. The download is {}.",
                        help::version(),
                        crate::doc::file_size(file.size as usize)
                    )),
                    buttons.child(
                        button("update-install", "Update", Variant::Primary)
                            .on_click(move |_, _, _| install(state)),
                    ),
                ),
                (found, _) => (
                    muted(format!(
                        "{}, so it can't update by itself.",
                        found.err().unwrap_or("There is no build for this system".into())
                    )),
                    buttons.child(button("update-page", "Open Download Page", Variant::Primary).on_click(
                        move |_, _, _| {
                            if let Err(error) = crate::files::open_address(&format!("{RELEASES}/latest")) {
                                toast::error(error);
                            }
                        },
                    )),
                ),
            }
        }
    };
    div()
        .w(px(500.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().font_weight(FontWeight::MEDIUM).child("What's new"))
        .child(notes(&release.notes))
        .child(status)
        .child(buttons)
        .into_any_element()
}

fn restart(ws: Workspace, state: State) {
    state.open.set(false);
    if let Err(error) = crate::safety::request_restart(ws) {
        toast::error(error);
    }
}

// ---- Commands -------------------------------------------------------------

fn check_command() -> CommandResult {
    let state = STATE.get().ok_or("Updates aren't ready")?;
    if !command::from_automation() {
        match state.phase.get_untracked() {
            Phase::Idle => look(state, true),
            Phase::Checking => {}
            // Already known: show it.
            _ => state.open.set(true),
        }
        return Ok(json!({ "checking": true }));
    }
    let answer = std::thread::spawn(latest).join().map_err(|_| "The check failed unexpectedly")??;
    Ok(json!({
        "version": help::version(),
        "newer": answer.as_ref().map(|r| r.version.clone()),
        "notes": answer.map(|r| r.notes),
        "can_install": Install::find().is_ok(),
    }))
}

pub fn register_commands() {
    command::register(
        Command::new("help.check-updates", "Check for Updates…")
            .category("Help")
            .description("Look for a newer version of Quire")
            .run_with(|_| check_command()),
    );
    command::register(
        Command::new("help.auto-updates", "Check for Updates Automatically")
            .category("Help")
            .description("Whether Quire looks for a newer version once a day; it asks before downloading one")
            .param(Param::boolean("on", "On or off (toggles if left out)").optional())
            .run_with(|args| {
                let state = STATE.get().ok_or("Updates aren't ready")?;
                let on = args.opt::<bool>("on")?.unwrap_or(!state.auto.get_untracked());
                state.auto.set(on);
                toast::info(if on {
                    "Quire looks for updates once a day"
                } else {
                    "Quire no longer looks for updates by itself"
                });
                Ok(json!({ "on": on }))
            }),
    );
    command::register(
        Command::new("help.whats-new", "What's New")
            .category("Help")
            .description("What this version of Quire brought")
            .run_with(|_| -> Result<Value, String> {
                let state = STATE.get().ok_or("Updates aren't ready")?;
                if !command::from_automation() {
                    state.news_open.set(true);
                }
                Ok(json!({ "version": help::version(), "notes": news() }))
            }),
    );
}

/// Shows that `release` is there, as if just found.
#[cfg(test)]
pub fn pretend_found(version: &str, notes: &str) {
    let release = Release { version: version.into(), notes: notes.into(), files: Vec::new() };
    found(STATE.get().unwrap(), Ok(Some(release)), false);
}

/// Shows that it was installed.
#[cfg(test)]
pub fn pretend_installed() {
    let state = STATE.get().unwrap();
    let release = state.phase.get_untracked().release().unwrap().clone();
    installed(state, release, Ok(()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quire-update-{name}-{}", std::process::id()));
        remove(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn release(name: &str) -> String {
        json!({ "version": "9.0.0", "notes": "- New", "files": [
            { "system": "linux-x86_64", "name": name, "size": 3, "sha256": hex(&Sha256::digest(b"new")) }
        ]})
        .to_string()
    }

    fn sign(key: &SigningKey, text: &str) -> Vec<u8> {
        let signature = hex(&key.sign(text.as_bytes()).to_bytes());
        json!({ "signed": text, "signature": signature }).to_string().into_bytes()
    }

    #[test]
    fn only_later_versions_are_newer() {
        assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.99"));
        assert!(!newer("0.3.0", "0.3.0") && !newer("0.2.9", "0.3.0"));
        assert!(!newer("1.0.0-beta", "0.3.0") && !newer("1.0", "0.3.0") && !newer("0.4.0", ""));
    }

    #[test]
    fn an_update_must_be_signed_with_our_key() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let ours = key.verifying_key().to_bytes();
        let good = sign(&key, &release("Quire.AppImage"));
        assert_eq!(read_release(&good, &ours).unwrap().version, "9.0.0");
        // Another key, a changed text, no signature.
        assert!(read_release(&sign(&SigningKey::from_bytes(&[8; 32]), &release("a")), &ours).is_err());
        let changed = String::from_utf8(good).unwrap().replace("9.0.0", "9.0.1");
        assert!(read_release(changed.as_bytes(), &ours).unwrap_err().contains("signed"));
        assert!(read_release(release("a").as_bytes(), &ours).is_err());
        // The key built in is a real one, and not this one.
        assert!(read_release(&sign(&key, &release("a")), &KEY).unwrap_err().contains("signed"));
        // Names can't lead elsewhere, even signed.
        assert!(read_release(&sign(&key, &release("../../x")), &ours).is_err());
    }

    /// What packaging/release.py signs is what Quire accepts. Needs a file made
    /// with the real key: `QUIRE_SIGNED=update.json cargo test -- --ignored`.
    #[test]
    #[ignore = "needs a file signed for release"]
    fn a_real_release_is_accepted() {
        let bytes = std::fs::read(std::env::var_os("QUIRE_SIGNED").unwrap()).unwrap();
        let release = read_release(&bytes, &KEY).unwrap();
        assert_eq!(release.files.len(), 3);
        assert!(release.file().is_some() && !release.notes.is_empty());
    }

    #[test]
    fn a_wrong_download_is_refused() {
        let dir = folder("receive");
        let to = dir.join("file");
        let file: ReleaseFile =
            serde_json::from_value(serde_json::from_str::<Value>(&release("a")).unwrap()["files"][0].clone())
                .unwrap();
        assert_eq!(receive(&b"new"[..], &to, &file, |_| true), Ok(()));
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        for wrong in [&b"neW"[..], b"ne", b"new and more", b""] {
            assert!(receive(wrong, &to, &file, |_| true).unwrap_err().contains("damaged"));
        }
        assert_eq!(receive(&b"new"[..], &to, &file, |_| false).unwrap_err(), crate::jobs::CANCELLED);
        remove(&dir);
    }

    #[test]
    fn only_a_copy_of_our_own_is_replaced() {
        let dir = folder("find");
        let (image, mount) = (dir.join("Quire.AppImage"), dir.join("mount"));
        std::fs::write(&image, "old").unwrap();
        let exe = mount.join("usr/bin/quire");
        let of = |exe: &Path, image: Option<&PathBuf>, dir: Option<&PathBuf>| {
            Install::of("linux", exe, image.cloned(), dir.cloned())
        };
        assert_eq!(of(&exe, Some(&image), Some(&mount)), Ok(Install::AppImage(image.clone())));
        // Started from another program's AppImage, or not from one at all.
        assert!(of(Path::new("/usr/bin/quire"), Some(&image), Some(&mount)).is_err());
        assert!(of(&exe, None, None).is_err());
        // Built with cargo.
        let built = dir.join("target/release");
        std::fs::create_dir_all(&built).unwrap();
        std::fs::write(built.join(".cargo-lock"), "").unwrap();
        assert!(Install::of("windows", &built.join("quire.exe"), None, None).is_err());
        // macOS runs a downloaded app from a copy until it is moved.
        let moved = Path::new("/private/var/AppTranslocation/x/Quire.app/Contents/MacOS/quire");
        assert!(Install::of("macos", moved, None, None).unwrap_err().contains("Applications"));
        remove(&dir);
    }

    #[test]
    fn the_new_version_takes_the_old_ones_place() {
        let dir = folder("replace");
        let download = dir.join("download");
        // An AppImage keeps its name and that it may run.
        let image = dir.join("My Quire.AppImage");
        std::fs::write(&image, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(&download, "new").unwrap();
        Install::AppImage(image.clone()).replace_with(&download).unwrap();
        assert_eq!(std::fs::read(&image).unwrap(), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&image).unwrap().permissions().mode() & 0o777, 0o755);
        }

        // The Windows program comes out of its archive.
        let exe = dir.join("quire.exe");
        std::fs::write(&exe, "old").unwrap();
        let pack = |name: &str| {
            use std::io::Write;
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&download).unwrap());
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(b"new").unwrap();
            zip.finish().unwrap();
        };
        let install = Install::Exe(exe.clone());
        // Without it, the old one stays.
        pack("other.txt");
        assert!(install.replace_with(&download).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        pack("quire.exe");
        install.replace_with(&download).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        install.tidy();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing is left behind");
        remove(&dir);
    }

    #[test]
    fn this_version_has_release_notes() {
        assert!(news().contains("- "), "CHANGELOG.md has no section for {}", help::version());
        let log = "# Changes\n\n## 2.0.0 (today)\n\n- Two\n\n## 1.0.0\n\n- One\n";
        assert_eq!(section(log, "2.0.0"), Some("- Two"));
        assert_eq!(section(log, "1.0.0"), Some("- One"));
        assert_eq!(section(log, "1.0"), None);
    }
}
