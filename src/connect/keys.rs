//! The keys of the user's online services: finding out what they are good for, and keeping them.

use super::credentials;
use super::service::{self, Client, Refusal, Service};
use super::writer::{self, Trial};
use crate::config::ExamNotes;
use crate::events::{Emit, Event};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

/// Seconds that a model gets for the trial. A slower one is no fun to use.
const PATIENCE: u64 = 60;
/// Models that are tried when a key is added.
const TRIALS: usize = 6;
/// What Windows Credential Manager holds in one entry.
const MOST_BYTES: usize = 2560;

fn entry(service: &Service) -> String {
    match service.id {
        service::CUSTOM => "LectureNexus/Custom".to_owned(),
        _ => format!("LectureNexus/{}", service.name),
    }
}

/// The keys of a service, in the order they are used.
pub fn of(service: &Service) -> Vec<String> {
    let stored = credentials::read(&entry(service)).unwrap_or_else(|e| {
        tracing::warn!("Cannot read the keys for {}: {e:#}", service.name);
        None
    });
    let stored = stored.unwrap_or_default();
    stored.split(',').filter(|k| !k.is_empty()).map(str::to_owned).collect()
}

fn store(service: &Service, keys: &[String]) -> Result<()> {
    if keys.is_empty() {
        return credentials::delete(&entry(service));
    }
    let joined = keys.join(",");
    ensure!(joined.len() <= MOST_BYTES, "{} has too many keys, remove one first", service.name);
    credentials::write(&entry(service), &joined)
}

/// Enough to tell keys apart, and useless to anyone else.
pub fn mask(key: &str) -> String {
    let from = key.char_indices().rev().nth(3).map_or(0, |(at, _)| at);
    // Showing 4 letters of a short one would give much of it away.
    if key.chars().count() < 12 { "…".into() } else { format!("…{}", &key[from..]) }
}

fn client(service: &'static Service, cfg: &ExamNotes, url: &str) -> Result<Client> {
    let url = if url.trim().is_empty() { &cfg.custom_url } else { url };
    Client::new(service, url, Vec::new(), Vec::new(), PATIENCE)
}

/// Tests the keys in a text, and keeps those that work next to the ones that are there already.
/// Returns what was found out about each service, for the user to choose a model.
pub fn add(text: &str, chosen: &str, url: &str, model: &str, cfg: &ExamNotes, emit: &Emit) -> Result<Value> {
    let found = service::find_keys(text, service::find(chosen)?);
    ensure!(!found.is_empty(), "There is no key in this text. Copy the whole key and paste it here");
    let mut services: Vec<&'static Service> = Vec::new();
    for (service, _) in &found {
        if !services.iter().any(|s| s.id == service.id) {
            services.push(service);
        }
    }
    let results = services.into_iter().map(|service| {
        let keys = found.iter().filter(|(s, _)| s.id == service.id).map(|(_, k)| k.clone());
        add_to(service, keys.collect(), url, model, cfg, emit)
    });
    Ok(json!(results.collect::<Result<Vec<Value>>>()?))
}

fn add_to(
    service: &'static Service,
    new: Vec<String>,
    url: &str,
    model: &str,
    cfg: &ExamNotes,
    emit: &Emit,
) -> Result<Value> {
    let client = client(service, cfg, url)?;
    let mut trials: Vec<Trial> = Vec::new();
    let (mut good, mut bad) = (Vec::new(), Vec::new());
    for key in new {
        let checked = if trials.is_empty() {
            first_look(&client, &key, model, cfg, emit).map(|found| trials = found)
        } else {
            // The models are known by now, so this only has to show that the key works.
            check(&client, &key, &trials[0].model)
        };
        match checked {
            Ok(()) => good.push(key),
            Err(refusal) => {
                let reason = format!("{:#}", refusal.error());
                tracing::warn!("The key {} for {}: {reason}", mask(&key), service.name);
                bad.push(json!({ "key": mask(&key), "reason": reason }));
            }
        }
    }
    let mut keys = of(service);
    let fresh: Vec<String> = good.iter().filter(|k| !keys.contains(k)).cloned().collect();
    if !fresh.is_empty() {
        keys.extend(fresh);
        store(service, &keys)?;
    }
    tracing::info!("{}: {} keys work, {} do not", service.name, good.len(), bad.len());
    Ok(json!({
        "id": service.id, "name": service.name, "added": good.len(), "bad": bad, "models": trials,
    }))
}

/// Finds the models that work with a key, best first.
fn first_look(
    client: &Client,
    key: &str,
    model: &str,
    cfg: &ExamNotes,
    emit: &Emit,
) -> Result<Vec<Trial>, Refusal> {
    let models = match model.trim() {
        "" => {
            let models = client.list_models(key)?;
            service::candidates(client.service, &models, TRIALS)
        }
        model => vec![model.to_owned()],
    };
    try_some(client, key, &models, cfg, emit)
}

fn try_some(
    client: &Client,
    key: &str,
    models: &[String],
    cfg: &ExamNotes,
    emit: &Emit,
) -> Result<Vec<Trial>, Refusal> {
    writer::try_models(client, key, models, cfg, &|model, seconds, grade| {
        emit(Event::Tested { service: client.service.id, model: model.to_owned(), seconds, grade });
    })
}

/// A tiny question, because a list of models can be had without a key at some services.
fn check(client: &Client, key: &str, model: &str) -> Result<(), Refusal> {
    match client.call(model, key, "Reply with JSON only.", "Reply with {\"ok\": true}", 2000) {
        // It is known there, only busy.
        Err(Refusal::Busy(_)) => Ok(()),
        answer => answer.map(drop),
    }
}

/// Tries all keys of a service again. Returns what is wrong with each, or null.
pub fn test(service: &str, cfg: &ExamNotes) -> Result<Value> {
    let service = service::find(service)?;
    let client = client(service, cfg, "")?;
    let keys = of(service);
    let first = keys.first().context("There is no key for this service")?;
    let model = match cfg.models.get(service.id).and_then(|m| m.first()) {
        Some(model) => model.clone(),
        None => {
            let models = writer::suggest(&client, first).map_err(Refusal::error)?;
            models.into_iter().next().context("This service offers no model for this")?
        }
    };
    let state = |key: &String| check(&client, key, &model).err().map(|r| format!("{:#}", r.error()));
    Ok(json!(keys.iter().map(state).collect::<Vec<_>>()))
}

/// All models of a service that may be able to write notes.
pub fn models(service: &str, cfg: &ExamNotes) -> Result<Value> {
    let service = service::find(service)?;
    let keys = of(service);
    let key = keys.first().context("There is no key for this service")?;
    let models = client(service, cfg, "")?.list_models(key).map_err(Refusal::error)?;
    let usable = models.into_iter().map(|(m, _)| m).filter(|m| service::writes_text(m));
    Ok(json!(usable.collect::<Vec<_>>()))
}

/// Tries one more model of a service.
pub fn try_model(service: &str, model: &str, cfg: &ExamNotes, emit: &Emit) -> Result<Value> {
    let service = service::find(service)?;
    let client = client(service, cfg, "")?;
    let mut refusal = None;
    for key in of(service) {
        match try_some(&client, &key, &[model.to_owned()], cfg, emit) {
            Ok(trials) => return Ok(json!(trials[0])),
            Err(r @ (Refusal::Key(_) | Refusal::Busy(_))) => refusal = Some(r),
            Err(r) => return Err(r.error()),
        }
    }
    Err(refusal.map_or_else(|| anyhow::anyhow!("There is no key for this service"), Refusal::error))
}

/// Forgets one key, by its place in the list and its masked form, or all keys of a service.
pub fn remove(service: &str, place: Option<usize>, masked: &str) -> Result<()> {
    let service = service::find(service)?;
    let mut keys = of(service);
    match place {
        Some(place) => {
            // The list on the screen can be out of date.
            ensure!(keys.get(place).is_some_and(|k| mask(k) == masked), "This key is gone already");
            keys.remove(place);
        }
        None => keys.clear(),
    }
    store(service, &keys)
}

/// Removes every key from this PC.
pub fn forget_all() -> Result<()> {
    service::SERVICES.iter().try_for_each(|s| store(s, &[]))
}

/// What the page shows about each service.
pub fn describe() -> Vec<Value> {
    let describe = |s: &Service| {
        json!({
            "id": s.id, "name": s.name, "note": s.note, "hasPage": !s.keys_page.is_empty(),
            "keys": of(s).iter().map(|k| mask(k)).collect::<Vec<_>>(),
        })
    };
    service::SERVICES.iter().map(describe).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_never_shown_in_full() {
        assert_eq!(mask("nvapi-0123456789abcdWXYZ"), "…WXYZ");
        assert_eq!(mask("short"), "…");
        assert_eq!(mask(""), "…");
    }
}
