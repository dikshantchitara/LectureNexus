//! Whichever language model can be had: the user's service first, then the others that have keys,
//! and then the model on this PC.

use super::ollama::{self, Ollama};
use super::service::{self, Client, Refusal, SERVICES, Service};
use super::keys;
use crate::config::{ExamNotes, LOCAL};
use anyhow::{Result, anyhow, ensure};
use serde_json::Value;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Seconds that a model gets for one part of a transcript.
const PATIENCE: u64 = 240;
/// Free keys allow a few requests a minute, so a short wait often helps.
const PAUSES: [u64; 2] = [6, 20];

pub struct Writer {
    services: Vec<Online>,
    /// Started on first use. Holds the reason if it cannot be.
    local: OnceLock<Result<Ollama, String>>,
    local_model: String,
    pauses: [Duration; 2],
}

struct Online {
    client: Client,
    /// It failed once, so the rest of this recording does not wait for it again.
    given_up: AtomicBool,
}

/// The services with keys, in the order they are asked.
fn connected(cfg: &ExamNotes) -> impl Iterator<Item = &'static Service> {
    let mut services: Vec<&Service> = SERVICES.iter().collect();
    services.sort_by_key(|s| s.id != cfg.service);
    let online = cfg.service != LOCAL;
    services.into_iter().filter(move |s| online && !keys::of(s).is_empty())
}

/// Whether there is a model at all.
pub fn is_available(cfg: &ExamNotes) -> bool {
    connected(cfg).next().is_some() || ollama::installed(&cfg.local_model).is_some()
}

/// Whether the model on this PC is all there is. It needs the whole PC while it works.
pub fn is_only_local(cfg: &ExamNotes) -> bool {
    connected(cfg).next().is_none()
}

impl Writer {
    pub fn connect(cfg: &ExamNotes) -> Result<Self> {
        ensure!(is_available(cfg), "Set up a language model on the AI page first");
        let client = |s: &'static Service| {
            let models = cfg.models.get(s.id).cloned().unwrap_or_default();
            Client::new(s, &cfg.custom_url, keys::of(s), models, PATIENCE)
        };
        // Trouble with one service must not get in the way of the others.
        let clients = connected(cfg).filter_map(|s| {
            client(s).inspect_err(|e| tracing::warn!("Cannot use {}: {e:#}", s.name)).ok()
        });
        Ok(Self::new(clients.collect(), &cfg.local_model))
    }

    fn new(clients: Vec<Client>, local_model: &str) -> Self {
        let online = |client| Online { client, given_up: AtomicBool::new(false) };
        Self {
            services: clients.into_iter().map(online).collect(),
            local: OnceLock::new(),
            local_model: local_model.to_owned(),
            pauses: PAUSES.map(Duration::from_secs),
        }
    }

    /// Whether only the model on this PC is left.
    pub fn is_local(&self) -> bool {
        self.services.iter().all(|s| s.given_up.load(Ordering::Relaxed))
    }

    /// Returns the JSON object in the answer, and who gave it.
    pub fn ask(&self, system: &str, user: &str, limit: u32) -> Result<(Value, String)> {
        let mut reasons: Vec<String> = Vec::new();
        for online in self.services.iter().filter(|s| !s.given_up.load(Ordering::Relaxed)) {
            let name = online.client.service.name;
            match self.ask_online(&online.client, system, user, limit) {
                Ok((answer, model)) => {
                    let model = model.rsplit('/').next().unwrap_or(&model);
                    return Ok((answer, format!("{model}, {name}")));
                }
                Err(refusal) => {
                    let reason = format!("{:#}", refusal.error());
                    tracing::warn!("{name} cannot help, trying the next one: {reason}");
                    online.given_up.store(true, Ordering::Relaxed);
                    reasons.push(reason);
                }
            }
        }
        let start = || Ollama::start(&self.local_model).map_err(|e| format!("{e:#}"));
        let answer = match self.local.get_or_init(start) {
            Ok(local) => local.ask(system, user, limit).map_err(|e| format!("{e:#}")),
            Err(reason) => Err(reason.clone()),
        };
        match answer {
            Ok((answer, model)) => Ok((answer, format!("{model}, this PC"))),
            Err(reason) => {
                reasons.push(reason);
                Err(anyhow!("{}", reasons.join(". ")))
            }
        }
    }

    fn ask_online(
        &self,
        client: &Client,
        system: &str,
        user: &str,
        limit: u32,
    ) -> Result<(Value, String), Refusal> {
        for pause in self.pauses {
            match client.ask(system, user, limit) {
                Err(Refusal::Busy(e)) => tracing::info!("{e:#}, waiting {pause:.0?}"),
                answer => return answer,
            }
            std::thread::sleep(pause);
        }
        client.ask(system, user, limit)
    }
}

/// Tries models on a small task, all at the same time. `report` gets each result as it comes.
/// Returns those that work, best first, or the reason why none does.
pub fn try_models(
    client: &Client,
    key: &str,
    models: &[String],
    cfg: &ExamNotes,
    report: &(dyn Fn(&str, f64, Option<u32>) + Sync),
) -> Result<Vec<Trial>, Refusal> {
    let (system, user) = crate::study::trial(cfg);
    let results: Vec<(Trial, Option<Refusal>)> = std::thread::scope(|scope| {
        let threads: Vec<_> = models
            .iter()
            .map(|model| {
                let (system, user) = (&system, &user);
                scope.spawn(move || {
                    let started = std::time::Instant::now();
                    let answer = client.call(model, key, system, user, 8000);
                    let answer =
                        answer.and_then(|t| super::find_json(&t).map_err(Refusal::Model));
                    let seconds = started.elapsed().as_secs_f64();
                    let (grade, refusal) = match answer {
                        Ok(answer) => (crate::study::grade(&answer), None),
                        Err(refusal) => (0, Some(refusal)),
                    };
                    report(model, seconds, refusal.is_none().then_some(grade));
                    (Trial { model: model.clone(), seconds, grade }, refusal)
                })
            })
            .collect();
        threads.into_iter().filter_map(|t| t.join().ok()).collect()
    });
    let mut working = Vec::new();
    let mut reason = Refusal::Model(anyhow!("No model could be tried"));
    for (trial, refusal) in results {
        match refusal {
            None => working.push(trial),
            // What is wrong with the key says more than what is wrong with a model.
            Some(refusal) if !matches!(reason, Refusal::Key(_)) => reason = refusal,
            Some(_) => {}
        }
    }
    if working.is_empty() {
        return Err(reason);
    }
    // A few points more are not worth a long wait.
    working.sort_by(|a, b| b.worth().total_cmp(&a.worth()));
    Ok(working)
}

/// How a model did on the small task.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Trial {
    pub model: String,
    pub seconds: f64,
    /// From 0 to 100.
    pub grade: u32,
}

impl Trial {
    fn worth(&self) -> f64 {
        f64::from(self.grade) - self.seconds.min(120.0) / 4.0
    }
}

/// Models to use at a service when none is saved, or all that were saved are gone.
pub fn suggest(client: &Client, key: &str) -> Result<Vec<String>, Refusal> {
    let models = client.list_models(key)?;
    Ok(service::candidates(client.service, &models, 6))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::tests::server;
    use serde_json::json;

    const GOOD: &str =
        r#"{"choices":[{"finish_reason":"stop","message":{"content":"{\"a\":1}"}}]}"#;

    fn writer(clients: Vec<Client>) -> Writer {
        Writer { pauses: [Duration::from_millis(1); 2], ..Writer::new(clients, "") }
    }

    #[test]
    fn a_busy_service_gets_a_second_chance() {
        let (base, seen) = server(vec![(429, "{}"), (429, "{}"), (200, GOOD)]);
        let writer = writer(vec![Client::at(&base, &["one", "two"], &["org/m"])]);
        assert_eq!(writer.ask("s", "u", 9).unwrap(), (json!({ "a": 1 }), "m, NVIDIA".into()));
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert!(!writer.is_local());
    }

    #[test]
    fn one_service_gives_way_to_the_next_and_then_to_this_pc() {
        let (first, tried_first) = server(vec![(401, "{}"); 9]);
        let (second, _) = server(vec![(200, GOOD), (402, "{}")]);
        let (local, _) = server(vec![
            (200, r#"{"message":{"content":"{\"b\":2}"},"done_reason":"stop"}"#);
            2
        ]);
        let writer =
            writer(vec![Client::at(&first, &["bad"], &["m"]), Client::at(&second, &["k"], &["n"])]);
        assert!(writer.local.set(Ok(Ollama::at(&local, "small:4b".into()))).is_ok());
        assert_eq!(writer.ask("s", "u", 9).unwrap().1, "n, NVIDIA");
        assert_eq!(writer.ask("s", "u", 9).unwrap().1, "small:4b, this PC");
        assert_eq!(writer.ask("s", "u", 9).unwrap().0["b"], 2);
        assert!(writer.is_local());
        assert_eq!(tried_first.lock().unwrap().len(), 1, "a refused service is not asked again");
    }

    #[test]
    fn without_any_model_the_reasons_are_given() {
        let (base, _) = server(vec![(401, "{}"); 9]);
        let writer = writer(vec![Client::at(&base, &["bad"], &["m"])]);
        assert!(writer.local.set(Err("Nothing here".into())).is_ok());
        let error = writer.ask("s", "u", 9).unwrap_err().to_string();
        assert_eq!(error, "NVIDIA does not accept this key. Nothing here");
    }

    #[test]
    fn working_models_are_found_and_the_reason_if_there_are_none() {
        let cfg = crate::config::Config::parse("").unwrap().exam_notes;
        let (base, _) = server(vec![(200, GOOD), (404, "{}")]);
        let client = Client::at(&base, &[], &[]);
        let models = ["a".to_owned(), "b".to_owned()];
        let reports = std::sync::Mutex::new(0);
        let count = |_: &str, _: f64, _: Option<u32>| *reports.lock().unwrap() += 1;
        assert_eq!(try_models(&client, "k", &models, &cfg, &count).unwrap().len(), 1);
        assert_eq!(*reports.lock().unwrap(), 2);
        let (base, _) = server(vec![(401, "{}"), (401, "{}")]);
        let client = Client::at(&base, &[], &[]);
        assert!(matches!(try_models(&client, "k", &models, &cfg, &count), Err(Refusal::Key(_))));
    }
}
