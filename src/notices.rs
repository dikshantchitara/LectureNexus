//! What the user should know: kept for the panel in the window, and shown by Windows.

use crate::install;
use crate::nlp::exporter;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastNotifier};
use windows::core::HSTRING;

/// How many are kept.
const KEPT: usize = 100;
/// The name Windows knows the app by.
const APP: &str = "LectureNexus";
const ICON: &[u8] = include_bytes!("icons/app.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Info,
    Done,
    Problem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notice {
    /// Seconds since 1970.
    time: i64,
    kind: Kind,
    title: String,
    text: String,
    /// The note or video that it is about.
    note: Option<String>,
    seen: bool,
}

pub struct Notices {
    file: PathBuf,
    /// Newest first.
    list: VecDeque<Notice>,
}

impl Notices {
    pub fn load(file: PathBuf) -> Self {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        Self { list: serde_json::from_str(&text).unwrap_or_default(), file }
    }

    pub fn list(&self) -> &VecDeque<Notice> {
        &self.list
    }

    /// Returns false if the newest one says the same already.
    pub fn add(&mut self, kind: Kind, title: &str, text: &str, note: Option<String>) -> bool {
        if self.list.front().is_some_and(|n| n.title == title && n.text == text && n.note == note) {
            return false;
        }
        // Something that keeps failing is listed once.
        if kind == Kind::Problem {
            self.list.retain(|n| n.title != title || n.text != text || n.note != note);
        }
        let (title, text) = (title.to_owned(), text.to_owned());
        let time = chrono::Local::now().timestamp();
        self.list.push_front(Notice { time, kind, title, text, note, seen: false });
        self.list.truncate(KEPT);
        self.save();
        true
    }

    /// Whether something with this title was said since midnight.
    pub fn said_today(&self, title: &str) -> bool {
        let day = |time| chrono::DateTime::from_timestamp(time, 0).map(|t| t.with_timezone(&chrono::Local).date_naive());
        let today = Some(chrono::Local::now().date_naive());
        self.list.iter().any(|n| n.title == title && day(n.time) == today)
    }

    pub fn mark_seen(&mut self) {
        if self.list.iter().any(|n| !n.seen) {
            self.list.iter_mut().for_each(|n| n.seen = true);
            self.save();
        }
    }

    pub fn clear(&mut self) {
        self.list.clear();
        self.save();
    }

    fn save(&self) {
        let text = serde_json::to_string(&self.list).unwrap_or_default();
        if let Err(e) = exporter::save(&self.file, &text) {
            tracing::warn!("Cannot keep the notifications: {e:#}");
        }
    }
}

type OnClick = Arc<dyn Fn(Option<String>) + Send + Sync>;

/// Notifications of Windows. They make no sound, because a recording would hear it.
pub struct Toaster {
    notifier: Option<ToastNotifier>,
    on_click: OnClick,
    /// A click is only reported while the notification is kept.
    shown: VecDeque<ToastNotification>,
}

impl Toaster {
    /// `data` is a folder for the icon. `on_click` gets the note that a notification is about.
    pub fn new(data: &Path, on_click: OnClick) -> Self {
        let notifier = introduce(data)
            .and_then(|()| Ok(ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP))?));
        let notifier = notifier.inspect_err(|e| tracing::warn!("Windows shows no notifications: {e:#}"));
        Self { notifier: notifier.ok(), on_click, shown: VecDeque::new() }
    }

    /// One with the same `tag` takes the place of the last.
    pub fn show(&mut self, title: &str, text: &str, tag: &str, note: Option<String>) {
        if let Err(e) = self.try_show(title, text, tag, note) {
            tracing::warn!("Windows did not show \"{title}\": {e:#}");
        }
    }

    fn try_show(&mut self, title: &str, text: &str, tag: &str, note: Option<String>) -> Result<()> {
        let Some(notifier) = &self.notifier else { return Ok(()) };
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(content(title, text)))?;
        let toast = ToastNotification::CreateToastNotification(&xml)?;
        if !tag.is_empty() {
            toast.SetTag(&HSTRING::from(tag))?;
        }
        let on_click = self.on_click.clone();
        toast.Activated(&TypedEventHandler::new(move |_, _| {
            on_click(note.clone());
            Ok(())
        }))?;
        notifier.Show(&toast)?;
        self.shown.push_front(toast);
        self.shown.truncate(8);
        Ok(())
    }
}

fn content(title: &str, text: &str) -> String {
    let plain = |s: &str| {
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    };
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual>\
         <audio silent=\"true\"/></toast>",
        plain(title),
        plain(text)
    )
}

/// Tells Windows the name and the icon to show. The app also runs without being installed.
fn introduce(data: &Path) -> Result<()> {
    let icon = data.join("icon.png");
    if std::fs::read(&icon).ok().as_deref() != Some(ICON) {
        std::fs::create_dir_all(data)?;
        std::fs::write(&icon, ICON)?;
    }
    let key = format!("Software\\Classes\\AppUserModelId\\{APP}");
    install::write_text(&key, "DisplayName", APP)?;
    install::write_text(&key, "IconUri", &icon.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_are_kept_and_not_repeated() {
        let file = std::env::temp_dir().join(format!("lecturenexus-notices-{}.json", std::process::id()));
        let mut notices = Notices::load(file.clone());
        assert!(notices.add(Kind::Done, "Ready", "Trees", Some("CS/Trees.md".into())));
        assert!(!notices.add(Kind::Done, "Ready", "Trees", Some("CS/Trees.md".into())));
        for _ in 0..2 {
            notices.add(Kind::Problem, "Offline", "Trees", None);
            notices.add(Kind::Info, "Paused", "", None);
        }
        assert_eq!(notices.list().iter().filter(|n| n.title == "Offline").count(), 1);
        for n in 0..KEPT + 5 {
            notices.add(Kind::Info, "Paused", &n.to_string(), None);
        }
        assert!(notices.said_today("Paused") && !notices.said_today("Ready 2"));
        notices.mark_seen();
        let mut again = Notices::load(file.clone());
        assert_eq!(again.list().len(), KEPT);
        assert!(again.list().iter().all(|n| n.seen) && again.list()[0].text == "104");
        again.clear();
        assert!(Notices::load(file.clone()).list().is_empty());
        std::fs::remove_file(file).unwrap();
        assert!(content("a < b & c\u{1}", "").contains("<text>a &lt; b &amp; c</text>"));
    }
}
