use anyhow::{Context, Result, ensure};
use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use toml::Table;

/// The language setting that switches between "en" and "hinglish" by itself.
pub const AUTO: &str = "auto";

/// Every default lives in this file. The user's own file holds only what they changed.
const DEFAULTS: &str = include_str!("config.default.toml");

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub language: String,
    pub output_dir: PathBuf,
    pub summary_ratio: f32,
    pub follow_video: bool,
    pub auto_record: bool,
    pub autosave_minutes: u64,
    pub threads: usize,
    pub silence_rms: f32,
    pub models: BTreeMap<String, PathBuf>,
    pub folder: Folder,
    pub notion: Notion,
    pub exam_notes: ExamNotes,
    pub hotkeys: Hotkeys,
    pub cues: CuePatterns,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    pub path: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Notion {
    /// Link to the page that notes are filed under.
    pub parent: String,
    pub auto_send: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExamNotes {
    pub auto_write: bool,
    pub nvidia_model: String,
    pub local_model: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Hotkeys {
    pub start: String,
    pub pause: String,
    pub export: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CuePatterns {
    pub alert: Vec<String>,
    pub definition: Vec<String>,
    pub complexity: Vec<String>,
    pub formula: Vec<String>,
}

impl Config {
    fn from_overrides(user: &Table) -> Result<Self> {
        let mut merged: Table = DEFAULTS.parse()?;
        merge(&mut merged, user.clone());
        let mut cfg: Config = merged.try_into()?;
        ensure!(
            (0.05..=1.0).contains(&cfg.summary_ratio),
            "summary_ratio must be between 0.05 and 1.0"
        );
        ensure!(
            (0.0..1.0).contains(&cfg.silence_rms),
            "silence_rms must be between 0.0 and 1.0"
        );
        ensure!(
            cfg.models.contains_key(&cfg.language) || cfg.language == AUTO,
            "There is no model for the language \"{}\"",
            cfg.language
        );
        ensure!(!cfg.models.contains_key(AUTO), "\"auto\" cannot name a model");
        crate::nlp::cue_detector::CueDetector::new(&cfg.cues)?;
        if cfg.output_dir.as_os_str().is_empty() {
            let user = UserDirs::new().context("No user profile found")?;
            let docs = user.document_dir().context("No Documents folder found")?;
            cfg.output_dir = docs.join("CrashNotes");
        }
        Ok(cfg)
    }

    #[cfg(test)]
    pub fn parse(text: &str) -> Result<Self> {
        Self::from_overrides(&text.parse()?)
    }

    pub fn whisper_threads(&self) -> usize {
        match self.threads {
            0 => {
                let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
                (cpus / 2).clamp(1, 4)
            }
            n => n,
        }
    }

    /// The model file for a language.
    pub fn find_model(&self, language: &str) -> Result<PathBuf> {
        let wanted = self.models.get(language).context("There is no model for this language")?;
        let exe = std::env::current_exe()?;
        exe.ancestors()
            .skip(1)
            .map(|dir| dir.join(wanted))
            .chain([wanted.clone()])
            .find(|p| p.is_file())
            .or_else(|| unpack_model(wanted))
            .with_context(|| {
                format!(
                    "Speech model not found: {}. Put it in the \"models\" folder next to {}.",
                    wanted.display(),
                    exe.file_name().unwrap_or_default().display()
                )
            })
    }
}

/// Writes a model that came inside the exe to the app's data folder, once.
#[cfg(feature = "bundled")]
fn unpack_model(wanted: &Path) -> Option<PathBuf> {
    const EN: &[u8] =
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/models/ggml-base.en-q5_1.bin"));
    const HINGLISH: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/models/ggml-hinglish-swift-q8_0.bin"
    ));
    let data = match wanted.to_str()? {
        "models/ggml-base.en-q5_1.bin" => EN,
        "models/ggml-hinglish-swift-q8_0.bin" => HINGLISH,
        _ => return None,
    };
    let path = project_dirs().ok()?.data_local_dir().join(wanted);
    if path.metadata().is_ok_and(|m| m.len() == data.len() as u64) {
        return Some(path);
    }
    // Renamed at the end, so an interrupted write never looks like a complete model.
    let part = path.with_extension("part");
    let written = std::fs::create_dir_all(path.parent()?)
        .and_then(|()| std::fs::write(&part, data))
        .and_then(|()| std::fs::rename(&part, &path));
    if let Err(e) = written {
        tracing::error!("Cannot unpack {}: {e}", path.display());
        return None;
    }
    Some(path)
}

#[cfg(not(feature = "bundled"))]
fn unpack_model(_: &Path) -> Option<PathBuf> {
    None
}

/// The live settings, shared by all threads.
pub struct Settings {
    path: PathBuf,
    state: Mutex<(Table, Arc<Config>)>,
}

impl Settings {
    /// Loads `path`, or the per-user config. A missing file means defaults.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = match path {
            Some(p) => p.to_owned(),
            None => project_dirs()?.config_dir().join("config.toml"),
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("Cannot read {}", path.display())),
        };
        let invalid = || format!("Invalid settings in {}", path.display());
        let user: Table = text.parse().with_context(invalid)?;
        let config = Config::from_overrides(&user).with_context(invalid)?;
        Ok(Self { path, state: Mutex::new((user, Arc::new(config))) })
    }

    pub fn get(&self) -> Arc<Config> {
        self.state.lock().unwrap().1.clone()
    }

    /// Applies and saves a partial change. Nothing changes if the result is invalid.
    pub fn change(&self, patch: Table) -> Result<Arc<Config>> {
        let mut state = self.state.lock().unwrap();
        let mut user = state.0.clone();
        merge(&mut user, patch);
        let config = Arc::new(Config::from_overrides(&user)?);
        std::fs::create_dir_all(self.path.parent().unwrap_or(&self.path))?;
        crate::nlp::exporter::save(&self.path, &toml::to_string_pretty(&user)?)?;
        *state = (user, config.clone());
        Ok(config)
    }
}

pub fn project_dirs() -> Result<ProjectDirs> {
    ProjectDirs::from("", "", "LectureNexus").context("No user profile found")
}

fn merge(base: &mut Table, over: Table) {
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_config_keeps_other_defaults() {
        let cfg = Config::parse("summary_ratio = 0.5\n[cues]\nalert = ['zebra']").unwrap();
        assert_eq!(cfg.summary_ratio, 0.5);
        assert_eq!(cfg.cues.alert, ["zebra"]);
        assert!(!cfg.cues.definition.is_empty());
        assert!((1..=4).contains(&cfg.whisper_threads()));
        assert!(cfg.output_dir.ends_with("CrashNotes"));
        // What automatic switching relies on.
        assert!(cfg.models.contains_key("en") && cfg.models.contains_key("hinglish"));
    }

    #[test]
    fn rejects_typos_and_bad_values() {
        assert!(Config::parse("sumary_ratio = 0.5").is_err());
        assert!(Config::parse("summary_ratio = 27").is_err());
        assert!(Config::parse("language = 'klingon'").is_err());
        assert!(Config::parse("[cues]\nalert = ['(']").is_err());
    }

    #[test]
    fn changes_are_saved_and_bad_ones_refused() {
        let dir = std::env::temp_dir().join(format!("lecturenexus-cfg-{}", std::process::id()));
        let path = dir.join("config.toml");
        let settings = Settings::load(Some(&path)).unwrap();
        settings.change("language = 'hinglish'".parse().unwrap()).unwrap();
        settings.change("[hotkeys]\nexport = 'Ctrl+Alt+E'".parse().unwrap()).unwrap();
        assert!(settings.change("summary_ratio = 9.0".parse().unwrap()).is_err());

        let cfg = Settings::load(Some(&path)).unwrap().get();
        assert_eq!((cfg.language.as_str(), cfg.hotkeys.export.as_str()), ("hinglish", "Ctrl+Alt+E"));
        assert_eq!(cfg.hotkeys.start, "Ctrl+Alt+R");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
