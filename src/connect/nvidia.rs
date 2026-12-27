//! Asks a language model hosted by NVIDIA. Free models come and go and are often busy, so there
//! are several to fall back on, and several keys can share the load.

use super::credentials;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const API: &str = "https://integrate.api.nvidia.com/v1";
/// Best first.
const MODELS: [&str; 3] = [
    "nvidia/nemotron-3.5-super-vl-120b-a12b",
    "qwen/qwen4-35b-a3b",
    "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
];

pub struct Nvidia {
    agent: ureq::Agent,
    base: String,
    keys: Vec<String>,
    models: Vec<String>,
    /// The model that answered last. The ones before it are not worth the wait again.
    best: AtomicUsize,
    /// Which key goes next.
    turn: AtomicUsize,
}

/// The keys in a text, which can be a whole .env file.
pub fn find_keys(text: &str) -> Vec<String> {
    let pattern = Regex::new(r"nvapi-[A-Za-z0-9_-]{20,}").expect("valid pattern");
    let mut keys: Vec<String> = Vec::new();
    for key in pattern.find_iter(text) {
        if !keys.iter().any(|k| k == key.as_str()) {
            keys.push(key.as_str().to_owned());
        }
    }
    keys
}

/// The keys the user connected, or else those in the environment.
fn stored_keys() -> Result<Vec<String>> {
    let text = match credentials::read(credentials::NVIDIA)? {
        Some(text) => text,
        None => ["NVIDIA_API_KEYS", "NVIDIA_API_KEY"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    Ok(find_keys(&text))
}

pub fn is_connected() -> bool {
    stored_keys().is_ok_and(|keys| !keys.is_empty())
}

impl Nvidia {
    /// `None` when no key is set up. `model` is tried before the built-in ones.
    pub fn connect(model: &str) -> Result<Option<Self>> {
        let keys = stored_keys()?;
        Ok((!keys.is_empty()).then(|| Self::new(API, keys, model, 120)))
    }

    pub fn new(base: &str, keys: Vec<String>, model: &str, patience: u64) -> Self {
        let mut models: Vec<String> = MODELS.iter().map(|m| m.to_string()).collect();
        let model = model.trim();
        if !model.is_empty() {
            models.retain(|m| m != model);
            models.insert(0, model.to_owned());
        }
        Self {
            agent: super::https_agent(Duration::from_secs(patience)),
            base: base.to_owned(),
            keys,
            models,
            best: AtomicUsize::new(0),
            turn: AtomicUsize::new(0),
        }
    }

    /// Checks that at least one key is accepted.
    pub fn check(keys: Vec<String>) -> Result<()> {
        ensure!(!keys.is_empty(), "There is no NVIDIA key in this text. Keys start with nvapi-");
        let nvidia = Self::new(API, keys, "", 40);
        nvidia.ask("Reply with the JSON {\"ok\":true} only.", "Hello", 300).map(drop)
    }

    /// Returns the JSON object in the model's answer, and the model's name.
    pub fn ask(&self, system: &str, user: &str, max_tokens: u32) -> Result<(Value, String)> {
        let mut last = anyhow::anyhow!("NVIDIA has no model for this");
        for (n, model) in self.models.iter().enumerate().skip(self.best.load(Ordering::Relaxed)) {
            // A busy key gets another chance with the next one.
            for _ in 0..self.keys.len().min(3) {
                let key = &self.keys[self.turn.fetch_add(1, Ordering::Relaxed) % self.keys.len()];
                match self.call(model, key, system, user, max_tokens) {
                    Ok(answer) => {
                        self.best.store(n, Ordering::Relaxed);
                        return Ok((answer, model.clone()));
                    }
                    Err(Refusal::Key(e)) => last = e,
                    Err(Refusal::Model(e)) => {
                        tracing::warn!("{model}: {e:#}");
                        last = e;
                        break;
                    }
                    Err(Refusal::Network(e)) => return Err(e),
                }
            }
        }
        Err(last)
    }

    fn call(
        &self,
        model: &str,
        key: &str,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<Value, Refusal> {
        let body = json!({
            "model": model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "temperature": 0.2,
            "max_tokens": max_tokens,
        });
        let sent = self
            .agent
            .post(format!("{}/chat/completions", self.base))
            .header("Authorization", format!("Bearer {key}"))
            .send_json(&body);
        let mut response = match sent {
            Ok(response) => response,
            // A model that is asleep never answers, while the others may.
            Err(ureq::Error::Timeout(_)) => {
                return Err(Refusal::Model(anyhow::anyhow!("The model did not answer in time")));
            }
            Err(e) => {
                return Err(Refusal::Network(anyhow::Error::from(e).context("Cannot reach NVIDIA")));
            }
        };
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        match status {
            200..=299 => answer(&text).map_err(Refusal::Model),
            401 | 403 => Err(Refusal::Key(anyhow::anyhow!("NVIDIA does not accept this key"))),
            429 => Err(Refusal::Key(anyhow::anyhow!("NVIDIA's free limit is reached for now"))),
            _ => Err(Refusal::Model(anyhow::anyhow!("NVIDIA answered {status}"))),
        }
    }
}

enum Refusal {
    /// Another key may work.
    Key(anyhow::Error),
    /// Another model may work.
    Model(anyhow::Error),
    Network(anyhow::Error),
}

fn answer(reply: &str) -> Result<Value> {
    let reply: Value = serde_json::from_str(reply).context("Unreadable reply")?;
    let choice = &reply["choices"][0];
    ensure!(choice["finish_reason"] != "length", "The answer was cut off");
    let text = choice["message"]["content"].as_str().context("Empty reply")?;
    super::find_json(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_found_in_a_whole_env_file() {
        let (a, b) = ("nvapi-aaaaaaaaaaaaaaaaaaaaaa_1", "nvapi-bbbbbbbbbbbbbbbbbbbbbb-2");
        let text = format!("# note\nNVIDIA_API_KEYS={a},{b}\nNVIDIA_API_KEY={a}\nURL=https://x");
        assert_eq!(find_keys(&text), [a, b]);
        assert!(find_keys("nothing here").is_empty());
    }

    #[test]
    fn json_is_found_in_a_chatty_reply() {
        let reply = |text: &str, reason: &str| {
            json!({ "choices": [{ "finish_reason": reason, "message": { "content": text } }] })
                .to_string()
        };
        let good = reply("Here you go:\n```json\n{\"a\": 1}\n```", "stop");
        assert_eq!(answer(&good).unwrap()["a"], 1);
        assert!(answer(&reply("{\"a\": 1}", "length")).is_err());
        assert!(answer(&reply("sorry", "stop")).is_err());
        assert!(answer("<html>").is_err());
    }
}
