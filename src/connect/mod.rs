//! Everything outside this app: language models, and copies of the notes in other apps. The online
//! ones are off until the user sets them up.

pub mod credentials;
pub mod keys;
pub mod notion;
pub mod ollama;
pub mod service;
pub mod writer;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// Finds the JSON object in an answer, which models like to wrap in a remark or a code block.
fn find_json(text: &str) -> Result<Value> {
    let ends = text.find('{').zip(text.rfind('}')).filter(|(from, to)| from < to);
    let (from, to) = ends.context("The answer is not JSON")?;
    serde_json::from_str(&text[from..=to]).context("The answer is not valid JSON")
}

/// Uses the TLS and the certificates that come with Windows. Statuses are for the caller to judge.
pub fn https_agent(timeout: Option<Duration>) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(timeout)
        .http_status_as_error(false)
        .build()
        .into()
}

/// Copies a note into another folder (an Obsidian vault, a synced drive), keeping its channel
/// folder.
pub fn copy_to_folder(target: &Path, root: &Path, note: &Path) -> Result<()> {
    ensure!(target.is_dir(), "The connected folder {} does not exist", target.display());
    let copy = target.join("LectureNexus").join(note.strip_prefix(root)?);
    std::fs::create_dir_all(copy.parent().unwrap_or(target))?;
    std::fs::copy(note, &copy).with_context(|| format!("Cannot write {}", copy.display()))?;
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    /// Gives these answers one after another. Also returns the head of each request.
    pub fn server(answers: Vec<(u16, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let mut reader = BufReader::new(listener.accept().unwrap().0);
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                log.lock().unwrap().push(head);
                let size = body.len();
                let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}");
                reader.get_mut().write_all(reply.as_bytes()).unwrap();
            }
        });
        (base, seen)
    }
}
