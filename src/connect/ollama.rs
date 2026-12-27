//! A language model on this PC, run by Ollama (ollama.com). It is started when it is needed and
//! stopped afterwards, so it takes no memory the rest of the time.

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const API: &str = "http://127.0.0.1:11434";
/// Fits a 6 GB graphics card and reads Hindi and English. Offered when there is no model yet.
pub const MODEL: &str = "qwen3.5:4b";
/// Room for the task, a part of a transcript and the answer.
const CONTEXT: u32 = 16_384;

pub struct Ollama {
    agent: ureq::Agent,
    base: String,
    model: String,
    /// One request at a time, or waiting ones would run out of time.
    turn: Mutex<()>,
    _server: Option<Server>,
}

impl Ollama {
    /// `model` may be empty, for any model that is there.
    pub fn start(model: &str) -> Result<Self> {
        let model = installed(model).context("There is no language model on this PC")?;
        let server = serve()?;
        Ok(Self { _server: server, ..Self::at(API, model) })
    }

    pub(super) fn at(base: &str, model: String) -> Self {
        let agent = agent(Some(Duration::from_secs(15 * 60)));
        Self { agent, base: base.to_owned(), model, turn: Mutex::new(()), _server: None }
    }

    /// Returns the JSON object in the model's answer, and the model's name.
    pub fn ask(&self, system: &str, user: &str, max_tokens: u32) -> Result<(Value, String)> {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "stream": false,
            "think": false,
            "format": "json",
            "options": { "temperature": 0.2, "num_ctx": CONTEXT, "num_predict": max_tokens },
        });
        let mut response = self
            .agent
            .post(format!("{}/api/chat", self.base))
            .send_json(&body)
            .context("The model on this PC does not answer")?;
        let reply: Value = response.body_mut().read_json().context("Unreadable reply")?;
        if let Some(error) = reply["error"].as_str() {
            bail!("The model on this PC failed: {error}");
        }
        ensure!(reply["done_reason"] != "length", "The answer was cut off");
        let text = reply["message"]["content"].as_str().context("Empty reply")?;
        Ok((super::find_json(text)?, self.model.clone()))
    }
}

/// Downloads the offered model. `progress` gets the percentage.
pub fn download(progress: impl Fn(u64)) -> Result<()> {
    let _server = serve()?;
    let mut response = agent(None)
        .post(format!("{API}/api/pull"))
        .send_json(json!({ "model": MODEL }))
        .context("Cannot start the download")?;
    let mut last = None;
    for line in BufReader::new(response.body_mut().as_reader()).lines() {
        let step: Value = serde_json::from_str(&line.context("The download was interrupted")?)?;
        if let Some(error) = step["error"].as_str() {
            bail!("Cannot download the model: {error}");
        }
        if step["status"] == "success" {
            return Ok(());
        }
        // The model is one big file next to some tiny ones.
        let (done, total) = (step["completed"].as_u64(), step["total"].as_u64().unwrap_or(0));
        let percent = done.filter(|_| total > 100_000_000).map(|done| done * 100 / total);
        if percent.is_some() && percent != last {
            last = percent;
            progress(percent.unwrap_or(0));
        }
    }
    bail!("The download was interrupted, start it again to go on")
}

/// The Ollama program, if it is installed.
pub fn program() -> Option<PathBuf> {
    let usual = std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("Programs/Ollama"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    usual.into_iter().chain(std::env::split_paths(&path)).map(|d| d.join("ollama.exe")).find(|p| p.is_file())
}

/// The name of the model to use: the wanted one, else the offered one, else any other.
pub fn installed(wanted: &str) -> Option<String> {
    program()?;
    let folder = match std::env::var_os("OLLAMA_MODELS") {
        Some(folder) => PathBuf::from(folder),
        None => Path::new(&std::env::var_os("USERPROFILE")?).join(".ollama/models"),
    };
    choose(models_in(&folder.join("manifests/registry.ollama.ai/library")), wanted)
}

/// Read from disk, because asking Ollama would mean starting it.
fn models_in(library: &Path) -> Vec<String> {
    let list = |folder: &Path| std::fs::read_dir(folder).into_iter().flatten().flatten();
    let name = |entry: &std::fs::DirEntry| entry.file_name().to_string_lossy().into_owned();
    let mut models: Vec<String> = list(library)
        .flat_map(|m| list(&m.path()).map(move |tag| format!("{}:{}", name(&m), name(&tag))))
        .filter(|m| !m.contains("embed"))
        .collect();
    models.sort();
    models
}

fn choose(models: Vec<String>, wanted: &str) -> Option<String> {
    let has = |name: &str| models.iter().find(|m| *m == name).cloned();
    has(wanted.trim()).or_else(|| has(MODEL)).or_else(|| models.first().cloned())
}

fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(timeout)
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into()
}

/// Starts Ollama, unless it runs already.
fn serve() -> Result<Option<Server>> {
    let quick = agent(Some(Duration::from_secs(2)));
    let answers = || quick.get(format!("{API}/api/version")).call().is_ok();
    if answers() {
        return Ok(None);
    }
    let server = Server::spawn(&program().context("Ollama is not installed")?)?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if answers() {
            return Ok(Some(server));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(anyhow!("Ollama does not start"))
}

/// Ollama and the processes it starts. Windows ends them all when the handle closes, which also
/// happens if this app crashes.
struct Server(HANDLE);

// SAFETY: a job handle can be used and closed from any thread.
unsafe impl Send for Server {}
// SAFETY: as above, and nothing is done with it before it is dropped.
unsafe impl Sync for Server {}

impl Server {
    fn spawn(program: &Path) -> Result<Self> {
        // SAFETY: plain Win32 calls. `limits` is of the type that the class asks for.
        unsafe {
            let job = Self(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of_val(&limits) as u32;
            let class = JobObjectExtendedLimitInformation;
            let limited = SetInformationJobObject(job.0, class, (&raw const limits).cast(), size);
            ensure!(limited != 0, "Cannot start Ollama: {}", std::io::Error::last_os_error());
            let mut child = Command::new(program)
                .arg("serve")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .context("Cannot start Ollama")?;
            if AssignProcessToJobObject(job.0, child.as_raw_handle()) == 0 {
                let error = std::io::Error::last_os_error();
                let _ = child.kill();
                bail!("Cannot start Ollama: {error}");
            }
            Ok(job)
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::tests::server;

    #[test]
    fn the_best_installed_model_is_chosen() {
        let dir = std::env::temp_dir().join(format!("lecturenexus-models-{}", std::process::id()));
        for file in ["zephyr/7b", "nomic-embed-text/latest", "gemma3/4b"] {
            let file = dir.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let models = models_in(&dir);
        assert_eq!(models, ["gemma3:4b", "zephyr:7b"]);
        assert_eq!(choose(models.clone(), " zephyr:7b").unwrap(), "zephyr:7b");
        assert_eq!(choose(models.clone(), "gone").unwrap(), "gemma3:4b");
        assert_eq!(choose([models, vec![MODEL.into()]].concat(), "").unwrap(), MODEL);
        assert!(choose(models_in(Path::new("nowhere")), "").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn answers_and_errors_are_understood() {
        let good = r#"{"message":{"content":"{\"a\":1}"},"done_reason":"stop"}"#;
        let (base, _) = server(vec![(200, good), (404, r#"{"error":"model not found"}"#)]);
        let ollama = Ollama::at(&base, "m".into());
        assert_eq!(ollama.ask("s", "u", 9).unwrap(), (json!({ "a": 1 }), "m".into()));
        assert!(ollama.ask("s", "u", 9).unwrap_err().to_string().contains("model not found"));
    }
}
