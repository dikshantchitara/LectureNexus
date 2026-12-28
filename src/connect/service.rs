//! Online services that run language models. All of them understand the same requests, so one
//! client serves them all. It moves on to a backup key or another model when one fails.

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The service the user describes with an address of their own.
pub const CUSTOM: &str = "custom";

pub struct Service {
    pub id: &'static str,
    pub name: &'static str,
    url: &'static str,
    /// Where to get a key.
    pub keys_page: &'static str,
    /// What helps with choosing.
    pub note: &'static str,
    /// How its keys begin, if that tells them apart from all others.
    prefix: &'static str,
    /// Parts of the names of models that are worth trying first, best first. New models that are
    /// not in here are tried too, so this list may grow old.
    known: &'static [&'static str],
}

pub const SERVICES: [Service; 10] = [
    Service {
        id: "nvidia",
        name: "NVIDIA",
        url: "https://integrate.api.nvidia.com/v1",
        keys_page: "https://build.nvidia.com/settings/api-keys",
        note: "free",
        prefix: "nvapi-",
        known: &[
            "nemotron-3.5-super",
            "qwen4",
            "glm-5",
            "kimi-k3",
            "minimax-m",
            "step-5",
            "nemotron-3-nano-omni",
            "nemotron-3.5-lightning",
        ],
    },
    Service {
        id: "google",
        name: "Google Gemini",
        url: "https://generativelanguage.googleapis.com/v1beta/openai",
        keys_page: "https://aistudio.google.com/apikey",
        note: "free to start",
        prefix: "AIza",
        known: &["gemini-helium", "gemini-4", "flash", "gemini-3"],
    },
    Service {
        id: "groq",
        name: "Groq",
        url: "https://api.groq.com/openai/v1",
        keys_page: "https://console.groq.com/keys",
        note: "free to start, very fast",
        prefix: "gsk_",
        known: &["gpt-oss-120b", "qwen3", "minimax", "llama-3.3-70b", "gpt-oss-20b"],
    },
    Service {
        id: "openrouter",
        name: "OpenRouter",
        url: "https://openrouter.ai/api/v1",
        keys_page: "https://openrouter.ai/settings/keys",
        note: "many companies with one key, some free",
        prefix: "sk-or-",
        known: &[
            "nemotron-3.5-super-vl:free",
            "glm-5.3:free",
            "nemotron-3-ultra-550b-a55b:free",
            "gemma-4-31b-it:free",
            "claude-sonnet",
            "gemini-helium",
        ],
    },
    Service {
        id: "openai",
        name: "OpenAI",
        url: "https://api.openai.com/v1",
        keys_page: "https://platform.openai.com/api-keys",
        note: "paid",
        prefix: "sk-proj-",
        known: &["-sol", "-astra", "-terra", "-mini", "gpt-6", "gpt-5"],
    },
    Service {
        id: "anthropic",
        name: "Claude",
        url: "https://api.anthropic.com/v1",
        keys_page: "https://platform.claude.com/settings/keys",
        note: "paid",
        prefix: "sk-ant-",
        known: &["claude-sonnet", "claude-opus", "claude-haiku"],
    },
    Service {
        id: "mistral",
        name: "Mistral",
        url: "https://api.mistral.ai/v1",
        keys_page: "https://console.mistral.ai/api-keys",
        note: "free to start",
        prefix: "",
        known: &["mistral-large", "mistral-medium", "mistral-5", "mistral-small"],
    },
    Service {
        id: "deepseek",
        name: "DeepSeek",
        url: "https://api.deepseek.com",
        keys_page: "https://platform.deepseek.com/api_keys",
        note: "paid, low price",
        prefix: "",
        known: &["pro", "flash", "chat"],
    },
    Service {
        id: "xai",
        name: "xAI Grok",
        url: "https://api.x.ai/v1",
        keys_page: "https://console.x.ai",
        note: "paid",
        prefix: "xai-",
        known: &["grok-4"],
    },
    Service {
        id: CUSTOM,
        name: "Another service",
        url: "",
        keys_page: "",
        note: "you need its address",
        prefix: "",
        known: &[],
    },
];

/// Words in the names of models that do something else than write text.
const OTHER_WORK: &[&str] = &[
    "embed", "guard", "safety", "rerank", "tts", "audio", "whisper", "transcribe", "image", "dall-e",
    "sora", "moderation", "realtime", "live", "clip", "ocr", "code", "cyber", "translate", "pii",
    "detector", "decision", "decider", "cosmos", "calibration", "lyria", "banana", "veo", "imagen",
    "robotics", "computer-use", "batch", "search", "legal", "retriev", "reward", "orpheus", "aqa",
    "-pro-", "davinci", "babbage", "multi-agent", "research", "speech", "parakeet", "topic-control",
    "pixtral", "gpt-3.5", "deplot", "vila", "neva", "bolt",
];

pub fn find(id: &str) -> Result<&'static Service> {
    SERVICES.iter().find(|s| s.id == id).with_context(|| format!("Unknown service {id}"))
}

/// The keys in a text, which can be a whole .env file with keys of several services. Keys that do
/// not show where they belong are taken to be of `chosen`.
pub fn find_keys(text: &str, chosen: &'static Service) -> Vec<(&'static Service, String)> {
    let mut found: Vec<(&'static Service, String)> = Vec::new();
    let in_key = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    for word in text.split(|c| !in_key(c)) {
        let own = SERVICES.iter().find(|s| !s.prefix.is_empty() && word.starts_with(s.prefix));
        let looks_right = word.len() >= 20 && word.contains(|c: char| c.is_ascii_digit());
        let service = match own {
            _ if chosen.id == CUSTOM && word.len() >= 8 => chosen,
            Some(own) if word.len() >= 20 => own,
            // Unlike an address or the name of a variable.
            None if looks_right && !word.contains(".com") && !word.contains("_KEY") => chosen,
            _ => continue,
        };
        if !found.iter().any(|(_, key)| key == word) {
            found.push((service, word.to_owned()));
        }
    }
    // Next to a key that shows where it belongs, the rest is names of models and the like.
    if !chosen.prefix.is_empty() && found.iter().any(|(s, key)| marked(s, key)) {
        found.retain(|(s, key)| marked(s, key));
    }
    found
}

fn marked(service: &Service, key: &str) -> bool {
    !service.prefix.is_empty() && key.starts_with(service.prefix)
}

/// Checks and tidies the address of a service that the user typed.
pub fn clean_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/chat/completions").unwrap_or(url);
    let host = url.split("://").nth(1).unwrap_or_default().split(['/', ':']).next().unwrap_or("");
    let here = matches!(host, "localhost" | "127.0.0.1") || host.starts_with("192.168.");
    ensure!(
        !host.is_empty() && (url.starts_with("https://") || url.starts_with("http://") && here),
        "The address must start with https://"
    );
    Ok(url.to_owned())
}

/// Models worth a test, the most promising first. `models` come with the time they were made.
pub fn candidates(service: &Service, models: &[(String, u64)], most: usize) -> Vec<String> {
    let usable: Vec<&(String, u64)> = models.iter().filter(|(m, _)| writes_text(m)).collect();
    let mut picked: Vec<String> = Vec::new();
    for part in service.known {
        // The newest version, and its plain name instead of a dated copy.
        let best = usable
            .iter()
            .filter(|(m, _)| m.contains(part) && !picked.contains(m))
            .max_by_key(|(m, _)| (version(m), Reverse(m.len())));
        picked.extend(best.map(|(m, _)| m.clone()));
    }
    let mut others: Vec<_> = usable.into_iter().filter(|(m, _)| !picked.contains(m)).collect();
    others.sort_by_key(|(_, made)| Reverse(*made));
    picked.truncate(most.saturating_sub(2));
    let room = most - picked.len();
    picked.extend(others.into_iter().take(room).map(|(m, _)| m.clone()));
    picked
}

pub fn writes_text(model: &str) -> bool {
    let name = format!("{}-", model.to_lowercase());
    !OTHER_WORK.iter().any(|w| name.contains(w))
}

/// The first number in a name, so that 5.10 comes after 5.9.
fn version(model: &str) -> (u32, u32) {
    let name = model.rsplit('/').next().unwrap_or(model);
    let from = name.find(|c: char| c.is_ascii_digit()).unwrap_or(name.len());
    let mut parts = name[from..].split(|c: char| !c.is_ascii_digit());
    let mut next = || parts.next().and_then(|n| n.parse().ok()).filter(|n| *n < 1000).unwrap_or(0);
    (next(), next())
}

/// Why there is no answer, and with it what may still help.
#[derive(Debug)]
pub enum Refusal {
    /// Another key.
    Key(anyhow::Error),
    /// Another key, or time.
    Busy(anyhow::Error),
    /// Another model.
    Model(anyhow::Error),
    /// Another service.
    Network(anyhow::Error),
}

impl Refusal {
    pub fn error(self) -> anyhow::Error {
        match self {
            Self::Key(e) | Self::Busy(e) | Self::Model(e) | Self::Network(e) => e,
        }
    }
}

pub struct Client {
    agent: ureq::Agent,
    pub service: &'static Service,
    base: String,
    keys: Vec<String>,
    /// Best first.
    models: Vec<String>,
    /// Found when none of those can be used, because services retire models all the time.
    replacements: OnceLock<Vec<String>>,
    /// The key and the model that worked last. Those before them are not worth the wait again.
    key: AtomicUsize,
    model: AtomicUsize,
}

impl Client {
    /// `url` is for the user's own service. `patience` is in seconds.
    pub fn new(
        service: &'static Service,
        url: &str,
        keys: Vec<String>,
        models: Vec<String>,
        patience: u64,
    ) -> Result<Self> {
        Ok(Self {
            agent: super::https_agent(Some(Duration::from_secs(patience))),
            service,
            base: if service.id == CUSTOM { clean_url(url)? } else { service.url.to_owned() },
            keys,
            models,
            replacements: OnceLock::new(),
            key: AtomicUsize::new(0),
            model: AtomicUsize::new(0),
        })
    }

    #[cfg(test)]
    pub fn at(base: &str, keys: &[&str], models: &[&str]) -> Self {
        let own = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        let mut client = Self::new(&SERVICES[0], "", own(keys), own(models), 5).unwrap();
        client.base = base.to_owned();
        client
    }

    /// Returns the JSON object in the answer, and the model that gave it.
    pub fn ask(&self, system: &str, user: &str, limit: u32) -> Result<(Value, String), Refusal> {
        let answer = self.ask_models(&self.models, &self.model, system, user, limit);
        if !matches!(answer, Err(Refusal::Model(_))) {
            return answer;
        }
        let replacements = self.replacements.get_or_init(|| {
            let key = self.key.load(Ordering::Relaxed) % self.keys.len().max(1);
            let list = self.keys.get(key).and_then(|key| self.list_models(key).ok());
            let mut found = candidates(self.service, &list.unwrap_or_default(), 4);
            found.retain(|m| !self.models.contains(m));
            tracing::info!("Other models to try at {}: {found:?}", self.service.name);
            found
        });
        if replacements.is_empty() {
            return answer;
        }
        self.ask_models(replacements, &AtomicUsize::new(0), system, user, limit)
    }

    fn ask_models(
        &self,
        models: &[String],
        first: &AtomicUsize,
        system: &str,
        user: &str,
        limit: u32,
    ) -> Result<(Value, String), Refusal> {
        let name = self.service.name;
        let mut last = Refusal::Model(anyhow!("{name} has no model that works for this"));
        for (n, model) in models.iter().enumerate().skip(first.load(Ordering::Relaxed)) {
            let mut busy = None;
            for _ in 0..self.keys.len() {
                let at = self.key.load(Ordering::Relaxed);
                match self.call(model, &self.keys[at % self.keys.len()], system, user, limit) {
                    Ok(text) => match super::find_json(&text) {
                        Ok(answer) => {
                            first.store(n, Ordering::Relaxed);
                            return Ok((answer, model.clone()));
                        }
                        Err(e) => {
                            last = Refusal::Model(e);
                            break;
                        }
                    },
                    Err(refusal @ (Refusal::Key(_) | Refusal::Busy(_))) => {
                        // Unless another thread has moved on already.
                        let _ = self.key.compare_exchange(
                            at,
                            at + 1,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        );
                        if matches!(refusal, Refusal::Busy(_)) {
                            busy = Some(refusal);
                        } else {
                            last = refusal;
                        }
                    }
                    Err(refusal @ Refusal::Network(_)) => return Err(refusal),
                    Err(refusal) => {
                        last = refusal;
                        break;
                    }
                }
            }
            last = busy.unwrap_or(last);
            match &last {
                // No other model would accept these keys.
                Refusal::Key(_) => return Err(last),
                Refusal::Model(e) | Refusal::Busy(e) | Refusal::Network(e) => {
                    tracing::warn!("{model}: {e:#}");
                }
            }
        }
        Err(last)
    }

    /// One question to one model with one key. Returns the text of the answer.
    pub fn call(
        &self,
        model: &str,
        key: &str,
        system: &str,
        user: &str,
        limit: u32,
    ) -> Result<String, Refusal> {
        let plain = json!({
            "model": model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
        });
        let mut tuned = plain.clone();
        tuned["temperature"] = json!(0.2);
        // Without a limit some services stop after a few lines.
        tuned["max_tokens"] = json!(limit);
        // Some models refuse these settings. They get the question without them.
        let refuses = matches!(self.service.id, "openai" | "anthropic");
        let tries = if refuses { [&plain, &tuned] } else { [&tuned, &plain] };
        let mut answer = self.send(key, tries[0])?;
        if matches!(answer.0, 400 | 422) && !is_about_key(&answer.1) {
            answer = self.send(key, tries[1])?;
        }
        self.read(answer)
    }

    fn send(&self, key: &str, body: &Value) -> Result<(u16, String), Refusal> {
        let request = self
            .agent
            .post(format!("{}/chat/completions", self.base))
            .header("Authorization", format!("Bearer {key}"));
        self.finish(request.send_json(body))
    }

    fn finish(
        &self,
        sent: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<(u16, String), Refusal> {
        let name = self.service.name;
        match sent {
            Ok(mut response) => {
                let text = response.body_mut().read_to_string();
                Ok((response.status().as_u16(), text.unwrap_or_default()))
            }
            // A model that is asleep never answers, while the others may.
            Err(ureq::Error::Timeout(_)) => {
                Err(Refusal::Model(anyhow!("The model did not answer in time")))
            }
            Err(e) => {
                let reached = format!("Cannot reach {name}, check the internet connection");
                Err(Refusal::Network(anyhow::Error::from(e).context(reached)))
            }
        }
    }

    fn read(&self, (status, text): (u16, String)) -> Result<String, Refusal> {
        let name = self.service.name;
        let lower = text.to_lowercase();
        match status {
            200..=299 => read_reply(&text).map_err(Refusal::Model),
            401 | 403 => Err(Refusal::Key(anyhow!("{name} does not accept this key"))),
            400 if is_about_key(&text) => {
                Err(Refusal::Key(anyhow!("{name} does not accept this key")))
            }
            402 => Err(Refusal::Key(anyhow!("There is no credit left at {name}"))),
            429 if ["quota", "credit", "billing"].iter().any(|w| lower.contains(w)) => {
                Err(Refusal::Busy(anyhow!("The limit or credit of this key at {name} is used up")))
            }
            429 => Err(Refusal::Busy(anyhow!("{name} is limiting this key for a moment"))),
            404 => Err(Refusal::Model(anyhow!("{name} does not offer this model to you"))),
            500.. => Err(Refusal::Model(anyhow!("{name} has a problem right now ({status})"))),
            _ => Err(Refusal::Model(anyhow!("{name} refused the question ({status})"))),
        }
    }

    /// The models on offer, with the time each was made, if the service tells.
    pub fn list_models(&self, key: &str) -> Result<Vec<(String, u64)>, Refusal> {
        let request = self
            .agent
            .get(format!("{}/models", self.base))
            .header("Authorization", format!("Bearer {key}"));
        // Claude wants its key in a header of its own here.
        let request = match self.service.id {
            "anthropic" => request.header("x-api-key", key).header("anthropic-version", "2023-06-01"),
            _ => request,
        };
        let (status, text) = self.finish(request.call())?;
        if !(200..300).contains(&status) {
            return self.read((status, text)).map(|_| Vec::new());
        }
        let list: Value = serde_json::from_str(&text)
            .map_err(|_| Refusal::Model(anyhow!("{} sent no list of models", self.service.name)))?;
        let made = |m: &Value| m["created"].as_u64().unwrap_or(0);
        let models = list["data"].as_array().into_iter().flatten();
        let mut models: Vec<_> = models
            .filter_map(|m| Some((m["id"].as_str()?.trim_start_matches("models/").to_owned(), made(m))))
            .collect();
        models.sort();
        models.dedup_by(|a, b| a.0 == b.0);
        Ok(models)
    }
}

/// Google reports a bad key like any other mistake in the request.
fn is_about_key(text: &str) -> bool {
    let text = text.to_lowercase();
    text.contains("api key") || text.contains("api_key")
}

fn read_reply(reply: &str) -> Result<String> {
    let reply: Value = serde_json::from_str(reply).context("Unreadable reply")?;
    let choice = &reply["choices"][0];
    ensure!(choice["finish_reason"] != "length", "The answer was cut off");
    let text = choice["message"]["content"].as_str().context("Empty reply")?;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::tests::server;

    const GOOD: &str =
        r#"{"choices":[{"finish_reason":"stop","message":{"content":"Sure:\n```json\n{\"a\":1}\n```"}}]}"#;

    #[test]
    fn keys_are_sorted_to_their_services() {
        let env = "# mine\nNVIDIA_API_KEYS=nvapi-aaaaaaaaaaaaaaaa1,nvapi-bbbbbbbbbbbbbbbb2\n\
            NVIDIA_API_KEY=nvapi-aaaaaaaaaaaaaaaa1\nNVIDIA_BASE_URL=https://integrate.api.nvidia.com/v1\n\
            NVIDIA_MODEL=meta/llama-3.3-70b-instruct\n\
            OPENAI='sk-proj-cccccccccccccccc3'\nANTHROPIC_API_KEY=sk-ant-dddddddddddddddd4";
        let found = find_keys(env, find("groq").unwrap());
        let ids: Vec<_> = found.iter().map(|(s, _)| s.id).collect();
        assert_eq!(ids, ["nvidia", "nvidia", "openai", "anthropic"]);
        // These have no mark of their own, so the user's choice decides.
        let plain = "sk-0123456789abcdef0123456789abcdef";
        assert_eq!(find_keys(plain, find("deepseek").unwrap())[0].0.id, "deepseek");
        assert_eq!(find_keys(plain, find("openai").unwrap())[0].0.id, "openai");
        assert_eq!(find_keys("my-secret", find(CUSTOM).unwrap()).len(), 1);
        assert!(find_keys("no key in this text", find("openai").unwrap()).is_empty());
    }

    #[test]
    fn addresses_are_tidied_and_unsafe_ones_refused() {
        assert_eq!(clean_url(" https://a.b/v1/chat/completions/ ").unwrap(), "https://a.b/v1");
        assert_eq!(clean_url("http://localhost:1234/v1").unwrap(), "http://localhost:1234/v1");
        for bad in ["http://a.b/v1", "a.b/v1", "", "https://", "http://localhost.evil.com"] {
            assert!(clean_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn promising_models_come_first_and_new_ones_get_a_chance() {
        let models = [
            ("gpt-6.2-sol", 5), ("gpt-6.10-sol", 6), ("gpt-6.10-sol-2026-12-01", 6),
            ("gpt-6.3-astra", 7), ("text-embedding-4", 9), ("gpt-7-luna", 9), ("gpt-realtime-3", 9),
            ("o9", 8),
        ]
        .map(|(m, t)| (m.to_owned(), t));
        let picked = candidates(find("openai").unwrap(), &models, 5);
        assert_eq!(picked[..2], ["gpt-6.10-sol", "gpt-6.3-astra"]);
        assert!(picked.contains(&"gpt-7-luna".to_owned()), "{picked:?}");
        assert!(!picked.iter().any(|m| m.contains("embedding") || m.contains("realtime")));
        assert_eq!(picked.len(), 5);
        assert!(candidates(find(CUSTOM).unwrap(), &models[..1], 5) == ["gpt-6.2-sol"]);
    }

    #[test]
    fn a_failing_key_gives_way_to_the_backup_and_stays_away() {
        let (base, seen) = server(vec![(401, "{}"), (200, GOOD), (200, GOOD)]);
        let client = Client::at(&base, &["one", "two"], &["m"]);
        assert_eq!(client.ask("s", "u", 9).unwrap(), (json!({ "a": 1 }), "m".into()));
        client.ask("s", "u", 9).unwrap();
        let seen = seen.lock().unwrap();
        let keys: Vec<_> = seen.iter().map(|r| r.contains("Bearer one")).collect();
        assert_eq!(keys, [true, false, false]);
    }

    #[test]
    fn a_failing_model_gives_way_to_the_next_one() {
        let cut = r#"{"choices":[{"finish_reason":"length","message":{"content":"{"}}]}"#;
        let (base, _) = server(vec![(404, "{}"), (500, "{}"), (200, cut), (200, GOOD)]);
        let client = Client::at(&base, &["one", "two"], &["a", "b", "c", "d"]);
        assert_eq!(client.ask("s", "u", 9).unwrap().1, "d");
    }

    #[test]
    fn retired_models_are_replaced() {
        let list = r#"{"data":[{"id":"old"},{"id":"org/qwen4-35b"},{"id":"embed-1"}]}"#;
        let (base, _) = server(vec![(404, "{}"), (200, list), (200, GOOD)]);
        let client = Client::at(&base, &["one"], &["old"]);
        assert_eq!(client.ask("s", "u", 9).unwrap().1, "org/qwen4-35b");
    }

    #[test]
    fn settings_that_a_model_refuses_are_left_out() {
        let (base, seen) = server(vec![(400, r#"{"error":"temperature is not supported"}"#), (200, GOOD)]);
        Client::at(&base, &["one"], &["m"]).ask("s", "u", 9).unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn refusals_say_what_can_help() {
        let ask = |status, text| {
            let (base, _) = server(vec![(status, text); 2]);
            Client::at(&base, &["one"], &["m"]).ask("s", "u", 9).unwrap_err()
        };
        assert!(matches!(ask(400, r#"{"message":"Please pass a valid API key"}"#), Refusal::Key(_)));
        assert!(matches!(ask(402, "{}"), Refusal::Key(_)));
        assert!(matches!(ask(429, "{}"), Refusal::Busy(_)));
        assert!(ask(429, "insufficient_quota").error().to_string().contains("used up"));
        let nobody = Client::at("http://127.0.0.1:9", &["one"], &["m"]);
        assert!(matches!(nobody.ask("s", "u", 9), Err(Refusal::Network(_))));
    }

    #[test]
    fn model_lists_are_read() {
        let (base, _) = server(vec![
            (200, r#"{"data":[{"id":"models/gemini-4"},{"id":"b","created":7},{"id":"b","created":7}]}"#),
            (401, "{}"),
        ]);
        let client = Client::at(&base, &["one"], &[]);
        assert_eq!(client.list_models("one").unwrap(), [("b".into(), 7), ("gemini-4".into(), 0)]);
        assert!(matches!(client.list_models("one"), Err(Refusal::Key(_))));
    }
}
