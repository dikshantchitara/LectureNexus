//! Whichever language model can be had: one at NVIDIA, or else one on this PC.

use super::nvidia::{self, Nvidia};
use super::ollama::{self, Ollama};
use crate::config::ExamNotes;
use anyhow::{Result, anyhow, ensure};
use serde_json::Value;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Writer {
    nvidia: Option<Nvidia>,
    /// NVIDIA failed once, so the rest of this lecture does not wait for it again.
    given_up: AtomicBool,
    /// Started on first use. Holds the reason if it cannot be.
    local: OnceLock<Result<Ollama, String>>,
    local_model: String,
}

/// Whether there is a model at all.
pub fn is_available(cfg: &ExamNotes) -> bool {
    nvidia::is_connected() || ollama::installed(&cfg.local_model).is_some()
}

impl Writer {
    pub fn connect(cfg: &ExamNotes) -> Result<Self> {
        ensure!(is_available(cfg), "Set up a language model under Connect first");
        // Trouble with the keys must not get in the way of the model on this PC.
        let nvidia = Nvidia::connect(&cfg.nvidia_model).unwrap_or_else(|e| {
            tracing::warn!("Cannot read the NVIDIA keys: {e:#}");
            None
        });
        Ok(Self::new(nvidia, &cfg.local_model))
    }

    fn new(nvidia: Option<Nvidia>, local_model: &str) -> Self {
        Self {
            nvidia,
            given_up: AtomicBool::new(false),
            local: OnceLock::new(),
            local_model: local_model.to_owned(),
        }
    }

    /// Returns the JSON object in the answer, and who gave it.
    pub fn ask(&self, system: &str, user: &str, max_tokens: u32) -> Result<(Value, String)> {
        let mut refusal = None;
        if let Some(nvidia) = &self.nvidia
            && !self.given_up.load(Ordering::Relaxed)
        {
            match nvidia.ask(system, user, max_tokens) {
                Ok((answer, model)) => {
                    let name = model.rsplit('/').next().unwrap_or(&model);
                    return Ok((answer, format!("{name}, NVIDIA")));
                }
                Err(e) => {
                    tracing::warn!("NVIDIA cannot help, trying the model on this PC: {e:#}");
                    self.given_up.store(true, Ordering::Relaxed);
                    refusal = Some(e);
                }
            }
        }
        let start = || Ollama::start(&self.local_model).map_err(|e| format!("{e:#}"));
        match (self.local.get_or_init(start), refusal) {
            (Ok(local), _) => {
                let (answer, model) = local.ask(system, user, max_tokens)?;
                Ok((answer, format!("{model}, this PC")))
            }
            (Err(local), Some(e)) => Err(anyhow!("{e:#}. {local}")),
            (Err(local), None) => Err(anyhow!("{local}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::tests::server;

    const GOOD: &str =
        r#"{"choices":[{"finish_reason":"stop","message":{"content":"{\"a\":1}"}}]}"#;

    fn nvidia(base: &str, keys: &[&str]) -> Nvidia {
        Nvidia::new(base, keys.iter().map(|k| k.to_string()).collect(), "", 5)
    }

    #[test]
    fn a_busy_key_gives_way_to_the_next_one() {
        let (base, seen) = server(vec![(429, "{}"), (200, GOOD)]);
        let writer = Writer::new(Some(nvidia(&base, &["one", "two"])), "");
        let (answer, by) = writer.ask("s", "u", 9).unwrap();
        assert_eq!(answer["a"], 1);
        assert_eq!(by, "nemotron-3.5-super-vl-120b-a12b, NVIDIA");
        let seen = seen.lock().unwrap();
        assert!(seen[0].contains("Bearer one") && seen[1].contains("Bearer two"), "{seen:?}");
    }

    #[test]
    fn a_missing_model_gives_way_to_the_next_one() {
        let (base, _) = server(vec![(404, "{}"), (200, GOOD)]);
        let by = Writer::new(Some(nvidia(&base, &["one"])), "").ask("s", "u", 9).unwrap().1;
        assert_eq!(by, "qwen4-35b-a3b, NVIDIA");
    }

    #[test]
    fn bad_keys_lead_to_the_model_on_this_pc() {
        let (base, seen) = server(vec![(401, "{}"); 9]);
        let (local, _) = server(vec![
            (200, r#"{"message":{"content":"{\"b\":2}"},"done_reason":"stop"}"#);
            2
        ]);
        let writer = Writer::new(Some(nvidia(&base, &["bad"])), "");
        assert!(writer.local.set(Ok(Ollama::at(&local, "small:4b".into()))).is_ok());
        assert_eq!(writer.ask("s", "u", 9).unwrap().1, "small:4b, this PC");
        let tries = seen.lock().unwrap().len();
        assert_eq!(writer.ask("s", "u", 9).unwrap().0["b"], 2);
        assert_eq!(seen.lock().unwrap().len(), tries, "NVIDIA is not asked again");
    }

    #[test]
    fn without_any_model_the_reason_is_given() {
        let (base, _) = server(vec![(401, "{}"); 9]);
        let writer = Writer::new(Some(nvidia(&base, &["bad"])), "");
        assert!(writer.local.set(Err("Nothing here".into())).is_ok());
        let error = writer.ask("s", "u", 9).unwrap_err().to_string();
        assert_eq!(error, "NVIDIA does not accept this key. Nothing here");
    }
}
