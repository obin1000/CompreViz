//! Finding and installing newer versions, published as releases on GitHub.
//!
//! Nothing is downloaded or replaced until the user asks for it.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Ui};
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{NAME, text};

pub const RELEASES: &str = "https://api.github.com/repos/obin1000/CompreViz/releases/latest";
pub const WEBSITE: &str = "https://github.com/obin1000/CompreViz";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether this app may replace itself. Only set for the published downloads:
/// one that was built by hand should not turn into something else.
pub const CAN_INSTALL: bool = match option_env!("COMPREVIZ_SELF_UPDATE") {
    Some(value) => !value.is_empty(),
    None => false,
};

/// The file in a release that is meant for this system. The names are set in
/// `.github/workflows/build.yml`.
const ASSET: Option<&str> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some("compreviz-windows-x86_64.exe")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("compreviz-linux-x86_64.tar.gz")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("compreviz-macos-arm64.tar.gz")
} else {
    None
};

/// More than any release should need.
const MAX_DOWNLOAD: u64 = 500 << 20;

#[derive(Clone, Debug)]
struct Release {
    version: Version,
    page: String,
    /// Absent if there is nothing for this system.
    download: Option<Download>,
}

#[derive(Clone, Debug)]
struct Download {
    url: String,
    size: u64,
    /// In hexadecimal.
    sha256: String,
}

enum Stage {
    Idle,
    Checking(Receiver<Result<Option<Release>, String>>),
    UpToDate,
    Available(Release),
    Installing { release: Release, done: Arc<AtomicU64>, result: Receiver<Result<PathBuf, String>> },
    Installed { version: Version, app: PathBuf },
    Failed { what: &'static str, reason: String },
}

pub struct Updater {
    url: String,
    stage: Stage,
    /// Whether the user asked for the check, and wants to know how it went.
    asked: bool,
}

impl Updater {
    pub fn new(url: &str) -> Self {
        Self { url: url.into(), stage: Stage::Idle, asked: false }
    }

    pub fn check(&mut self, asked: bool, ctx: &egui::Context) {
        self.asked = asked;
        if matches!(self.stage, Stage::Checking(_) | Stage::Installing { .. }) {
            return;
        }
        let url = self.url.clone();
        self.stage = Stage::Checking(in_background(ctx, move || find(&url, VERSION)));
    }

    fn install(&mut self, release: Release, download: Download, ctx: &egui::Context) {
        let done = Arc::new(AtomicU64::new(0));
        let progress = done.clone();
        let result = in_background(ctx, move || install(&download, &progress));
        self.stage = Stage::Installing { release, done, result };
    }

    fn poll(&mut self) {
        match &self.stage {
            Stage::Checking(result) => {
                let Some(result) = received(result) else { return };
                self.stage = match result {
                    Ok(Some(release)) => Stage::Available(release),
                    Ok(None) if self.asked => Stage::UpToDate,
                    Err(reason) if self.asked => {
                        Stage::Failed { what: "Could not check for updates", reason }
                    }
                    // Being offline is no reason to bother anyone.
                    Ok(None) | Err(_) => Stage::Idle,
                };
            }
            Stage::Installing { release, result, .. } => {
                let Some(result) = received(result) else { return };
                self.stage = match result {
                    Ok(app) => Stage::Installed { version: release.version.clone(), app },
                    Err(reason) => Stage::Failed { what: "Could not install the update", reason },
                };
            }
            _ => {}
        }
    }

    /// Shows a bar if there is something to tell. Returns the app to start
    /// if the user wants to restart.
    pub fn show(&mut self, ui: &mut Ui) -> Option<PathBuf> {
        self.poll();
        if matches!(self.stage, Stage::Idle)
            || matches!(self.stage, Stage::Checking(_) if !self.asked)
        {
            return None;
        }
        let mut restart = None;
        let mut close = false;
        let mut start = None;
        egui::Panel::top("update").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| match &self.stage {
                Stage::Idle => {}
                Stage::Checking(_) => {
                    ui.label("Checking for updates…");
                }
                Stage::UpToDate => {
                    ui.label(format!("{NAME} {VERSION} is the newest version."));
                    close = ui.button("Close").clicked();
                }
                Stage::Available(release) => {
                    ui.strong(format!("{NAME} {} is available.", release.version));
                    ui.label(format!("You have {VERSION}."));
                    if let Some(download) = release.download.as_ref().filter(|_| CAN_INSTALL)
                        && ui
                            .button("Update")
                            .on_hover_text(format!("Download {}", text::size(download.size)))
                            .clicked()
                    {
                        start = Some((release.clone(), download.clone()));
                    }
                    ui.hyperlink_to("What is new", &release.page);
                    close = ui.button("Not now").clicked();
                }
                Stage::Installing { release, done, .. } => {
                    ui.label(format!("Downloading {NAME} {}", release.version));
                    let size = release.download.as_ref().map_or(1, |download| download.size);
                    let done = done.load(Ordering::Relaxed) as f32 / size.max(1) as f32;
                    ui.add(egui::ProgressBar::new(done).desired_width(240.0));
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                }
                Stage::Installed { version, app } => {
                    ui.strong(format!("{NAME} {version} is installed."));
                    if ui.button("Restart now").clicked() {
                        restart = Some(app.clone());
                    }
                    close = ui.button("Later").clicked();
                }
                Stage::Failed { what, reason } => {
                    ui.label(format!("{what}: {reason}"));
                    ui.hyperlink_to("Download it yourself", format!("{WEBSITE}/releases/latest"));
                    close = ui.button("Close").clicked();
                }
            });
            ui.add_space(2.0);
        });
        if close {
            self.stage = Stage::Idle;
        }
        if let Some((release, download)) = start {
            self.install(release, download, ui.ctx());
        }
        restart
    }
}

fn in_background<T: Send + 'static>(
    ctx: &egui::Context,
    work: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
    let (sender, receiver) = channel();
    let ctx = ctx.clone();
    thread::spawn(move || {
        let _ = sender.send(work());
        ctx.request_repaint();
    });
    receiver
}

fn received<T>(receiver: &Receiver<Result<T, String>>) -> Option<Result<T, String>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err("it stopped unexpectedly".into())),
    }
}

fn get(url: &str, longest: Duration) -> Result<ureq::Body, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        // Also refuses to be sent on to an address without encryption. Only
        // the tests start from one.
        .https_only(!url.starts_with("http://127.0.0.1:"))
        .user_agent(format!("{NAME}/{VERSION}"))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(longest))
        .build()
        .into();
    Ok(agent.get(url).call()?.into_body())
}

/// Looks for a release that is newer than `current`.
fn find(url: &str, current: &str) -> Result<Option<Release>, String> {
    let answer = match get(url, Duration::from_secs(30)) {
        Ok(mut body) => body.read_to_string().map_err(|error| error.to_string())?,
        // Nothing has been released yet.
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let unclear = |_| "the answer was not understood".to_string();
    let answer: Value =
        serde_json::from_str(&answer).map_err(|error| unclear(error.to_string()))?;
    let tag = answer["tag_name"].as_str().unwrap_or_default();
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .map_err(|error| unclear(error.to_string()))?;
    if version <= Version::parse(current).expect("set by Cargo") {
        return Ok(None);
    }
    let download = answer["assets"].as_array().into_iter().flatten().find_map(|asset| {
        (asset["name"].as_str()? == ASSET?).then_some(())?;
        Some(Download {
            url: asset["browser_download_url"].as_str()?.into(),
            size: asset["size"].as_u64().filter(|&size| size <= MAX_DOWNLOAD)?,
            sha256: asset["digest"].as_str()?.strip_prefix("sha256:")?.into(),
        })
    });
    let page = answer["html_url"].as_str().filter(|page| page.starts_with(WEBSITE));
    let page = page.map_or_else(|| format!("{WEBSITE}/releases"), Into::into);
    Ok(Some(Release { version, page, download }))
}

/// Replaces this app, which keeps running until it is restarted. Returns where
/// the app is, because Linux no longer knows that afterwards.
fn install(download: &Download, done: &AtomicU64) -> Result<PathBuf, String> {
    let describe = |error: std::io::Error| error.to_string();
    let app = std::env::current_exe().map_err(describe)?;

    let body = get(&download.url, Duration::from_secs(30 * 60)).map_err(|e| e.to_string())?;
    let mut reader = body.into_reader().take(download.size + 1);
    let mut data = Vec::new();
    let mut part = [0; 64 << 10];
    loop {
        let len = reader.read(&mut part).map_err(describe)?;
        if len == 0 {
            break;
        }
        data.extend_from_slice(&part[..len]);
        done.store(data.len() as u64, Ordering::Relaxed);
    }
    let sha256: String = Sha256::digest(&data).iter().map(|byte| format!("{byte:02x}")).collect();
    if data.len() as u64 != download.size || !sha256.eq_ignore_ascii_case(&download.sha256) {
        return Err("the download is damaged".into());
    }

    let mut file = tempfile::NamedTempFile::new().map_err(describe)?;
    file.write_all(&unpack(data).map_err(describe)?).map_err(describe)?;
    // Windows does not let go of a file while it is open.
    let path = file.into_temp_path();
    self_replace::self_replace(&path).map_err(describe)?;
    Ok(app)
}

/// Takes the app out of a download.
fn unpack(data: Vec<u8>) -> std::io::Result<Vec<u8>> {
    if !ASSET.is_some_and(|name| name.ends_with(".tar.gz")) {
        return Ok(data);
    }
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&data[..]));
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.file_name().is_some_and(|name| name == "compreviz") {
            let mut app = Vec::new();
            entry.read_to_end(&mut app)?;
            return Ok(app);
        }
    }
    Err(std::io::Error::other("the download does not contain the app"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Answers every request with the contents that belong to its path.
    fn serve(files: impl FnOnce(&str) -> Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let files = files(&address);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    request.push(byte[0]);
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default();
                let (status, body) = match files.iter().find(|(name, _)| *name == path) {
                    Some((_, body)) => ("200 OK", &body[..]),
                    None => ("404 Not Found", &b""[..]),
                };
                let len = body.len();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(body);
            }
        });
        address
    }

    /// A download with the given contents as the app.
    fn pack(app: &[u8]) -> Vec<u8> {
        if !ASSET.unwrap().ends_with(".tar.gz") {
            return app.into();
        }
        let gzip = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        let mut archive = tar::Builder::new(gzip);
        let mut header = tar::Header::new_gnu();
        header.set_size(app.len() as u64);
        header.set_mode(0o755);
        archive.append_data(&mut header, "./compreviz", app).unwrap();
        archive.into_inner().unwrap().finish().unwrap()
    }

    fn release(tag: &str, address: &str, data: &[u8]) -> Vec<u8> {
        let sha256: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
        serde_json::json!({
            "tag_name": tag,
            "html_url": format!("{WEBSITE}/releases/tag/{tag}"),
            "assets": [
                { "name": "something-else", "browser_download_url": "", "size": 1, "digest": null },
                {
                    "name": ASSET,
                    "browser_download_url": format!("{address}/app"),
                    "size": data.len(),
                    "digest": format!("sha256:{sha256}"),
                },
            ],
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn finds_only_newer_versions() {
        let url = serve(|address| vec![("/latest", release("v1.10.0", address, b"app"))]);
        let url = format!("{url}/latest");
        let found = find(&url, "1.9.3").unwrap().expect("1.10 is newer than 1.9");
        assert_eq!(found.version, Version::new(1, 10, 0));
        assert_eq!(found.page, format!("{WEBSITE}/releases/tag/v1.10.0"));
        assert_eq!(found.download.unwrap().size, 3);
        assert!(find(&url, "1.10.0").unwrap().is_none());
        assert!(find(&url, "2.0.0").unwrap().is_none());
    }

    #[test]
    fn copes_with_strange_answers() {
        let url = serve(|_| vec![("/text", b"hello".into()), ("/empty", b"{}".into())]);
        assert!(find(&format!("{url}/nothing-released"), "1.0.0").unwrap().is_none());
        assert!(find(&format!("{url}/text"), "1.0.0").is_err());
        assert!(find(&format!("{url}/empty"), "1.0.0").is_err());
    }

    #[test]
    fn refuses_unencrypted_addresses() {
        assert!(find("http://example.invalid/latest", "1.0.0").unwrap_err().contains("https"));
    }

    #[test]
    fn refuses_damaged_downloads() {
        let url = serve(|_| vec![("/app", b"not what was promised".into())]);
        for size in [21, 5, 100] {
            let download = Download { url: format!("{url}/app"), size, sha256: "00".repeat(32) };
            let error = install(&download, &AtomicU64::new(0)).unwrap_err();
            assert_eq!(error, "the download is damaged");
        }
    }

    const CHILD: &str = "COMPREVIZ_TEST_RELEASES";

    /// Lets a copy of this test program replace itself.
    #[test]
    fn replaces_the_running_app() {
        let new = b"the new version".repeat(1000);
        let data = pack(&new);
        let url =
            serve(|address| vec![("/latest", release("v99.0.0", address, &data)), ("/app", data)]);
        let folder = tempfile::tempdir().unwrap();
        let app = folder.path().join(format!("app{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(std::env::current_exe().unwrap(), &app).unwrap();
        let result = std::process::Command::new(&app)
            .args(["--ignored", "--exact", "update::tests::in_the_copy"])
            .env(CHILD, format!("{url}/latest"))
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
        assert!(std::fs::read(&app).unwrap() == new, "the app was not replaced");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(std::fs::metadata(&app).unwrap().permissions().mode() & 0o100, 0);
        }
    }

    #[test]
    #[ignore = "started by the test above"]
    fn in_the_copy() {
        let Ok(url) = std::env::var(CHILD) else { return };
        let download = find(&url, VERSION).unwrap().unwrap().download.unwrap();
        let before = std::env::current_exe().unwrap();
        assert_eq!(install(&download, &AtomicU64::new(0)).unwrap(), before);
    }
}
