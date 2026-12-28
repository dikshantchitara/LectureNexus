//! Looks for a new version, fetches it and puts it in the place of this one. Only ever on request of
//! the user, or once a day if they want that, and never installed without a question.

use crate::connect::https_agent;
use crate::install;
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The file that a release must have.
const FILE: &str = "LectureNexus.exe";
/// Nothing larger is fetched.
const MOST: u64 = 1_000_000_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Release {
    pub version: String,
    /// What is new, in the words of the release.
    pub about: String,
    pub size: u64,
    #[serde(skip)]
    url: String,
    /// SHA-256 of the file.
    #[serde(skip)]
    digest: String,
}

fn get(url: &str, timeout: Option<Duration>) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    https_agent(timeout).get(url).header("User-Agent", "LectureNexus").call()
}

/// The exact reason only helps in the log.
fn unreachable(e: ureq::Error) -> anyhow::Error {
    tracing::warn!("Cannot reach the server for updates: {e}");
    anyhow::anyhow!("Cannot reach the server for updates. Check the internet connection")
}

/// What comes over an open line could be changed on the way.
fn is_safe(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://127.0.0.1:")
}

/// The numbers of "v1.2.3".
fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.trim_start_matches('v').split('.').map(|n| n.parse().ok());
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

/// The newest version, if it is newer than this one.
pub fn check(address: &str) -> Result<Option<Release>> {
    newer(&latest(address)?, env!("CARGO_PKG_VERSION"))
}

fn latest(address: &str) -> Result<Value> {
    ensure!(is_safe(address), "The address for updates must begin with https://");
    let mut response = get(address, Some(Duration::from_secs(20))).map_err(unreachable)?;
    match response.status().as_u16() {
        200 => {}
        404 => bail!("No version is published there yet"),
        code => bail!("The server for updates answers with error {code}"),
    }
    response.body_mut().read_json().context("The answer of the server cannot be read")
}

fn newer(found: &Value, than: &str) -> Result<Option<Release>> {
    let version = found["tag_name"].as_str().unwrap_or_default().trim_start_matches('v').to_owned();
    let published = numbers(&version).with_context(|| format!("The version \"{version}\" makes no sense"))?;
    if Some(published) <= numbers(than) {
        return Ok(None);
    }
    let files = found["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
    let file = files.iter().find(|f| f["name"] == FILE).with_context(|| format!("Version {version} has no {FILE}"))?;
    let text = |name: &str| file[name].as_str().unwrap_or_default().to_owned();
    let digest = text("digest").strip_prefix("sha256:").unwrap_or_default().to_lowercase();
    ensure!(digest.len() == 64, "Version {version} has no checksum, so it is not used");
    let about = found["body"].as_str().unwrap_or_default().chars().take(3000).collect();
    let (url, size) = (text("browser_download_url"), file["size"].as_u64().unwrap_or(0));
    ensure!(is_safe(&url) && (1..MOST).contains(&size), "The file of version {version} is not used");
    Ok(Some(Release { version, about, size, url, digest }))
}

/// Fetches a version into a folder and checks that it is whole. `progress` gets percent.
pub fn fetch(release: &Release, folder: &Path, progress: &dyn Fn(u64)) -> Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let place = folder.join("update.part");
    let fetched = fetch_to(&place, release, progress);
    if fetched.is_err() {
        let _ = std::fs::remove_file(&place);
    }
    fetched.map(|()| place)
}

fn fetch_to(place: &Path, release: &Release, progress: &dyn Fn(u64)) -> Result<()> {
    let mut file = std::fs::File::create(place).with_context(|| format!("Cannot write {}", place.display()))?;
    let mut response = get(&release.url, None).map_err(unreachable)?;
    ensure!(response.status() == 200, "The server answers with error {}", response.status().as_u16());
    // One byte more shows that the file is too large.
    let mut body = response.body_mut().with_config().limit(release.size + 1).reader();
    let (mut sum, mut done, mut last) = (Sha256::new(), 0, None);
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let n = body.read(&mut buffer).context("The download was interrupted")?;
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n]).context("Cannot save the download")?;
        sum.update(&buffer[..n]);
        done += n as u64;
        let percent = done * 100 / release.size;
        if last != Some(percent) {
            last = Some(percent);
            progress(percent.min(100));
        }
    }
    file.sync_all()?;
    let digest: String = sum.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let is_whole = done == release.size && digest == release.digest;
    ensure!(is_whole, "The download is damaged, so it is not used. Try again later");
    Ok(())
}

/// Puts a fetched version in the place of this one and starts it. It asks this one to leave.
pub fn start(fetched: &Path) -> Result<()> {
    let own = std::env::current_exe()?;
    // Next to the exe, because only within a drive the last step is all or nothing.
    let new = own.with_extension("new.exe");
    if let Err(e) = std::fs::copy(fetched, &new) {
        let _ = std::fs::remove_file(&new);
        return Err(e).context("Cannot write next to the app. Is the disk full, or the folder protected?");
    }
    let _ = std::fs::remove_file(fetched);
    install::swap(&new, &own)?;
    Command::new(&own).args(std::env::args_os().skip(1)).spawn().context("The new version does not start")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::TcpListener;

    fn release(version: &str, url: &str, bytes: &[u8]) -> Value {
        let digest: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
        json!({ "tag_name": version, "body": "New.", "assets": [{ "name": FILE, "size": bytes.len(),
            "browser_download_url": url, "digest": format!("sha256:{digest}") }] })
    }

    #[test]
    fn only_newer_and_complete_versions_count() {
        let url = "https://example.com/a.exe";
        assert_eq!(newer(&release("v0.10.0", url, b"x"), "0.9.9").unwrap().unwrap().version, "0.10.0");
        assert_eq!(newer(&release("0.9.9", url, b"x"), "0.9.9").unwrap(), None);
        assert_eq!(newer(&release("0.9.8", url, b"x"), "0.9.9").unwrap(), None);
        for bad in [release("next", url, b"x"), release("1.0.0", "http://example.com/a.exe", b"x"), json!({ "tag_name": "1.0.0" })] {
            assert!(newer(&bad, "0.9.9").is_err(), "{bad}");
        }
        let mut unsure = release("1.0.0", url, b"x");
        unsure["assets"][0]["digest"] = Value::Null;
        assert!(newer(&unsure, "0.9.9").is_err());
        assert!(check("http://example.com").is_err());
    }

    #[test]
    #[ignore = "fetches the published version from GitHub"]
    fn the_published_version_can_be_fetched() {
        let new = newer(&latest("https://api.github.com/repos/dikshantchitara/LectureNexus/releases/latest").unwrap(), "0.0.1").unwrap().unwrap();
        let folder = std::env::temp_dir().join(format!("lecturenexus-published-{}", std::process::id()));
        let place = fetch(&new, &folder, &|_| {}).unwrap();
        assert_eq!(std::fs::metadata(place).unwrap().len(), new.size);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_changed_download_is_refused() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.exe", server.local_addr().unwrap());
        let answers = std::thread::spawn(move || {
            for body in ["right", "wrong", "right and more"] {
                let (mut line, _) = server.accept().unwrap();
                let _ = line.read(&mut [0; 2048]);
                write!(line, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let folder = std::env::temp_dir().join(format!("lecturenexus-update-{}", std::process::id()));
        let new = newer(&release("9.0.0", &url, b"right"), "0.1.0").unwrap().unwrap();
        let place = fetch(&new, &folder, &|_| {}).unwrap();
        assert_eq!(std::fs::read(&place).unwrap(), b"right");
        for _ in 0..2 {
            assert!(fetch(&new, &folder, &|_| {}).is_err());
            assert!(!place.exists());
        }
        answers.join().unwrap();
        std::fs::remove_dir_all(folder).unwrap();
    }
}
