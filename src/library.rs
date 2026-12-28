//! The notes folder: listing, editing, and keeping what the user wrote safe.
//!
//! Each note has a twin in the transcripts folder that holds it exactly as the app wrote it. A note
//! that differs from its twin was edited, and is never overwritten by a recording.

use crate::config::{Config, Style};
use crate::connect::writer::Writer;
use crate::documents;
use crate::nlp::{NoteEngine, exporter};
use crate::media::Video;
use crate::session::{self, Session, TRANSCRIPTS, Transcript};
use crate::study;
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

#[derive(Debug, Serialize)]
pub struct Entry {
    /// Relative to the notes folder.
    pub path: String,
    pub title: String,
    /// The channel, or the group for lectures without one.
    pub folder: String,
    /// Seconds since 1970.
    pub modified: u64,
    pub duration: String,
    pub terms: Vec<String>,
    /// Times of the callouts and definitions, in seconds.
    pub callouts: Vec<u64>,
    pub definitions: Vec<u64>,
    /// Time of the last transcript line, in seconds.
    pub length: u64,
    /// The path of the video that goes with it, or nothing.
    pub video: String,
    /// The size of that video.
    pub bytes: u64,
    /// Whether there is a note. A video can be without one.
    pub note: bool,
    /// Written by a language model, not only picked from the transcript.
    pub exam: bool,
    pub edited: bool,
    pub starred: bool,
    /// How many passages the user highlighted.
    pub marks: usize,
}

/// All notes that contain every word of `query`, newest first.
pub fn list(root: &Path, query: &str) -> Vec<Entry> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut entries = Vec::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for item in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = item.path();
            // `file_type` does not follow links, so a link cannot send this in circles.
            if item.file_type().is_ok_and(|t| t.is_dir()) {
                if path != root.join(TRANSCRIPTS) {
                    folders.push(path);
                }
                continue;
            }
            let text = match path.extension().and_then(|e| e.to_str()) {
                Some("md") => std::fs::read_to_string(&path).unwrap_or_default(),
                Some("mp4") if !path.with_extension("md").exists() => String::new(),
                _ => continue,
            };
            let entry = describe(root, &path, &text);
            let haystack = format!("{} {}", entry.path, text).to_lowercase();
            if words.iter().all(|w| haystack.contains(w)) {
                entries.push(entry);
            }
        }
    }
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
    entries
}

fn describe(root: &Path, path: &Path, text: &str) -> Entry {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let video = video_of(path);
    let modified = path.metadata().and_then(|m| m.modified()).ok();
    let modified = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    let section = |heading: &'static str| {
        text.lines()
            .skip_while(move |l| !(l.starts_with("## ") && l.contains(heading)))
            .skip(1)
            .take_while(|l| !l.starts_with("## ") && !l.starts_with("<details>"))
    };
    let times = |heading: &'static str| section(heading).filter_map(line_time).collect::<Vec<u64>>();
    let kept = documents(root, path);
    let field = |name: &str| {
        let rest = text.split_once(name)?.1;
        Some(rest.split(['|', '\n']).next()?.trim().to_owned())
    };
    Entry {
        path: slashes(relative),
        title: text
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .map(|t| t.replace("&lt;", "<"))
            .unwrap_or_else(|| session::title_of(&path.file_stem().unwrap_or_default().to_string_lossy())),
        folder: slashes(relative.parent().unwrap_or(relative)),
        modified: modified.unwrap_or_default().as_secs(),
        duration: field("**Duration:**").or_else(|| field("**Length:**")).unwrap_or_default(),
        terms: section("Key Concepts")
            .flat_map(|l| l.split('`').skip(1).step_by(2))
            .map(str::to_owned)
            .collect(),
        callouts: [times("Callouts"), times("Decisions"), times("Action Items")].concat(),
        definitions: times("Definitions"),
        bytes: video.as_ref().and_then(|v| v.metadata().ok()).map_or(0, |m| m.len()),
        video: video.map_or(String::new(), |v| slashes(v.strip_prefix(root).unwrap_or(&v))),
        note: !is_video(path),
        exam: study::is_written_by_model(text),
        edited: !is_video(path) && is_edited(root, path),
        starred: kept.contains_key("star"),
        marks: kept.get("marks").and_then(|m| m.as_array()).map_or(0, Vec::len),
        length: text.lines().filter_map(line_time).max().unwrap_or(0),
    }
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub fn is_video(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "mp4")
}

/// The video that a note belongs to. Newer versions of a note share it.
pub fn video_of(note: &Path) -> Option<PathBuf> {
    let stem = note.file_stem()?.to_string_lossy();
    let first = stem.split(" (updated").next()?;
    [note.with_extension("mp4"), note.with_file_name(format!("{first}.mp4"))]
        .into_iter()
        .find(|v| v.is_file())
}

/// The document that a note was made from, if it is one that is kept.
pub fn original_of(note: &Path) -> Option<PathBuf> {
    let stem = note.file_stem()?.to_string_lossy();
    let first = stem.split(" (updated").next()?;
    documents::KEPT.iter().map(|kind| note.with_file_name(format!("{first}.{kind}"))).find(|p| p.is_file())
}

/// Turns a document into a note, with a copy of the document next to it. Returns the note.
pub fn add_document(cfg: &Config, file: &Path, progress: &dyn Fn(u64)) -> Result<PathBuf> {
    let root = &cfg.output_dir;
    progress(0);
    let pages = documents::read(file, progress)?;
    let title = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let video = session::unique(root, Video { title, author: "Documents".into() });
    let style = if cfg.kind == Style::Meeting { Style::Summary } else { cfg.kind };
    let mut session = Session::open(root, Some(video), style, chrono::Local::now(), 0.0)?;
    session.set_pages(pages.len())?;
    session.append(documents::segments(&pages), false, true, |_| None)?;
    let note = session.notes_path.clone();
    let kind = documents::kind(file);
    if documents::KEPT.contains(&kind.as_str()) {
        std::fs::copy(file, note.with_extension(kind)).context("Cannot copy the document")?;
    }
    let transcript = session::read_transcript(&transcript_of(root, &note)?)?;
    save_generated(root, &note, &render(cfg, &transcript)?)
}

/// Moves a finished video to its place.
pub fn keep_video(film: &Path, place: &Path) -> Result<()> {
    std::fs::create_dir_all(place.parent().unwrap_or(place))?;
    ensure!(!place.exists(), "There is already a video at {}", place.display());
    std::fs::rename(film, place)
        .with_context(|| format!("It is still at {}", film.display()))
}

/// Videos that a crash or a power cut left behind get a place in the library.
pub fn rescue(root: &Path, unfinished: &str) {
    for item in std::fs::read_dir(root.join(TRANSCRIPTS)).into_iter().flatten().flatten() {
        let path = item.path();
        let name = item.file_name().to_string_lossy().into_owned();
        if !is_video(&path) || !name.starts_with(unfinished) {
            continue;
        }
        let place = session::video_place(root, None, Style::Summary, session::written(&path));
        match keep_video(&path, &place) {
            Ok(()) => tracing::info!("Found an unfinished video, now {}", place.display()),
            // Another copy of the app may be recording it.
            Err(e) => tracing::warn!("Cannot rescue {}: {e:#}", path.display()),
        }
    }
}

/// The time of a "- `[MM:SS]` text" line, in seconds. It may have a box to tick.
fn line_time(line: &str) -> Option<u64> {
    let line = &line.replacen("- [ ] ", "- ", 1).replacen("- [x] ", "- ", 1);
    let (time, _) = line.strip_prefix("- `[")?.split_once(']')?;
    if let Some(page) = time.strip_prefix("p. ") {
        return Some(page.parse::<u64>().ok()? * documents::PAGE as u64);
    }
    time.split(':').try_fold(0, |total, part| Some(total * 60 + part.parse::<u64>().ok()?))
}

/// Resolves a path sent by the window, refusing anything outside the notes folder.
pub fn resolve(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_)))
            && path.extension().is_some_and(|e| e == "md" || e == "mp4"),
        "Not a note or video: {relative}"
    );
    Ok(root.join(path))
}

/// Where a note's twin is kept.
fn twin(root: &Path, note: &Path) -> Result<PathBuf> {
    Ok(root.join(TRANSCRIPTS).join(note.strip_prefix(root)?))
}

pub fn is_edited(root: &Path, note: &Path) -> bool {
    let twin = twin(root, note).and_then(|t| Ok(std::fs::read(t)?));
    match (std::fs::read(note), twin) {
        (Ok(note), Ok(twin)) => note != twin,
        // Without a twin, assume the user wrote it.
        (Ok(_), Err(_)) => true,
        (Err(_), _) => false,
    }
}

/// Writes a note made by the app. If the user edited the earlier version, that one is left alone
/// and the new one goes next to it. Returns the file written.
pub fn save_generated(root: &Path, note: &Path, markdown: &str) -> Result<PathBuf> {
    let stem = note.file_stem().unwrap_or_default().to_string_lossy();
    let mut target = note.to_owned();
    for n in 1.. {
        if !is_edited(root, &target) {
            break;
        }
        let mark = if n == 1 { "updated".to_owned() } else { format!("updated {n}") };
        target = note.with_file_name(format!("{stem} ({mark}).md"));
    }
    write_with_twin(root, &target, markdown)?;
    Ok(target)
}

fn write_with_twin(root: &Path, note: &Path, markdown: &str) -> Result<()> {
    let twin = twin(root, note)?;
    for path in [note, &twin] {
        std::fs::create_dir_all(path.parent().unwrap_or(root))?;
    }
    // The note first: a crash in between makes it look edited, which only costs a second file.
    exporter::save(note, markdown)?;
    exporter::save(&twin, markdown)
}

/// Saves the user's version. `base` is the text they started from, so that a change made by a
/// recording or another editor in the meantime is noticed.
pub fn save_edited(note: &Path, base: &str, markdown: &str) -> Result<()> {
    let current = std::fs::read_to_string(note).context("Cannot open this note")?;
    ensure!(current == base, "This note was changed by a recording or another program meanwhile");
    exporter::save(note, markdown)
}

fn transcript_of(root: &Path, note: &Path) -> Result<PathBuf> {
    let twin = twin(root, note)?;
    let stem = twin.file_stem().unwrap_or_default().to_string_lossy();
    // Lectures without a video are named by date, in two ways.
    let stem = stem.split(" (updated").next().unwrap_or_default();
    let dated = twin.with_file_name(format!("{}.txt", session::transcript_stem(stem)));
    Ok(dated)
}

fn header(transcript: &Transcript) -> exporter::Header<'_> {
    exporter::Header {
        video: transcript.video.as_ref(),
        style: transcript.style,
        started: transcript.started,
        duration: transcript.segments.iter().fold(0.0, |end, s| s.end.max(end)),
        model: "",
        skipped: 0.0,
        marks: &transcript.marks,
        pages: transcript.pages,
    }
}

pub fn render(cfg: &Config, transcript: &Transcript) -> Result<String> {
    let note = exporter::render(&header(transcript), &NoteEngine::new(cfg)?.build(&transcript.segments).with_speakers(&transcript.voices));
    Ok(with_places(transcript, note))
}

/// A document has pages where a recording has times.
fn with_places(transcript: &Transcript, note: String) -> String {
    if transcript.pages > 0 { exporter::number_pages(&note) } else { note }
}

/// Has a language model write better notes in place of a note. A note that the user edited is
/// kept, and the new one goes next to it. `style` changes what kind of recording it is taken for.
/// Returns the file written.
pub fn write_with_model(
    cfg: &Config,
    writer: &Writer,
    note: &Path,
    style: Option<Style>,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<PathBuf> {
    let root = &cfg.output_dir;
    let mut transcript = session::read_transcript(&transcript_of(root, note)?)
        .context("This note has no transcript to work from")?;
    transcript.style = style.unwrap_or(transcript.style);
    // Cleaned of sounds and stuck repetitions.
    let lines = NoteEngine::new(cfg)?.build(&transcript.segments).transcript;
    let about = about(&transcript);
    let (guide, model) =
        study::make(writer, &cfg.exam_notes, transcript.style, &about, &lines, progress)?;
    let fresh = with_places(&transcript, study::render(&header(&transcript), &model, &guide, &lines));
    let fresh = session::rename_voices(&fresh, &renamed(root, note, &transcript.voices))?;
    let mut fresh = keep_title(note, fresh)?;
    // A date says little, so a recording without a name gets one.
    let unnamed = fresh.lines().next().is_some_and(|l| l.contains(" — 20"));
    if transcript.video.is_none() && unnamed && !guide.title.trim().is_empty() {
        let rest = fresh.split_once('\n').map_or("", |(_, rest)| rest);
        fresh = format!("# {}\n{rest}", exporter::one_line(&guide.title));
    }
    save_generated(root, note, &fresh)
}

/// What helps a model to understand a transcript.
fn about(transcript: &Transcript) -> String {
    let mut about = format!("Title: {}\n", header(transcript).title());
    if let Some(author) = transcript.video.as_ref().map(|v| &v.author).filter(|a| !a.is_empty()) {
        about += &format!("From: {author}\n");
    }
    if transcript.pages > 0 {
        about += "This is the text of a document, not speech, so nothing was misheard. The number before \
                  a line is its page times 60.\n";
    }
    if !transcript.voices.is_empty() {
        let mut names = transcript.voices.clone();
        names.dedup();
        about += &format!("A name with a colon says who speaks from there on. Heard were: {}.\n", names.join(", "));
    }
    if transcript.voices.iter().any(|v| v == "Me") {
        about += "\"Me\" is the person who recorded this.\n";
    }
    if transcript.voices.iter().any(|v| v == "Others") {
        about += "\"Others\" is everyone else.\n";
    }
    about
}

/// The voices that got a name since `before` was read, for what a model wrote meanwhile.
fn renamed(root: &Path, note: &Path, before: &[String]) -> Vec<(String, String)> {
    let now = transcript_of(root, note).and_then(|t| session::read_transcript(&t));
    let now = now.map(|t| t.voices).unwrap_or_default();
    before.iter().cloned().zip(now).filter(|(old, new)| old != new).collect()
}

/// Who speaks in a recording: the names, how much of the talk is theirs in percent, and how they
/// begin, to recognise them.
pub fn voices(root: &Path, note: &Path) -> Vec<serde_json::Value> {
    let transcript = transcript_of(root, note).and_then(|t| session::read_transcript(&t));
    let Ok(transcript) = transcript else { return Vec::new() };
    let mut names = transcript.voices;
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    let mut all: Vec<(f64, String)> = vec![Default::default(); names.len()];
    let mut now = None;
    for s in &transcript.segments {
        let found = s.text.split_once(": ").and_then(|(who, _)| names.iter().position(|n| n == who));
        now = found.or(now);
        let Some(n) = now else { continue };
        all[n].0 += s.end - s.start;
        let words = found.map_or(s.text.as_str(), |n| &s.text[names[n].len() + 2..]);
        if words.len() > all[n].1.len() && all[n].1.len() < 40 {
            all[n].1 = words.chars().take(110).collect();
        }
    }
    let whole = all.iter().map(|a| a.0).sum::<f64>().max(0.01);
    let voice = |(name, (seconds, words)): (String, (f64, String))| {
        serde_json::json!({ "name": name, "share": (seconds / whole * 100.0).round(), "words": words })
    };
    names.into_iter().zip(all).map(voice).collect()
}

/// Gives the voices of a recording names, in everything that belongs to it.
pub fn name_voices(root: &Path, note: &Path, names: &[(String, String)]) -> Result<()> {
    let names: Vec<(String, String)> = names
        .iter()
        .map(|(old, new)| (old.clone(), new.split_whitespace().collect::<Vec<_>>().join(" ")))
        .filter(|(old, new)| !new.is_empty() && old != new)
        .collect();
    let odd = |c: char| c.is_control() || r#":*`"\<>[]#"#.contains(c);
    for (_, new) in &names {
        ensure!(new.chars().count() <= 40 && !new.contains(odd), "Use a short name without signs: {new}");
    }
    let transcript = transcript_of(root, note)?;
    for file in [note, &twin(root, note)?, &transcript] {
        if let Ok(text) = std::fs::read_to_string(file) {
            exporter::save(file, &session::rename_voices(&text, &names)?)?;
        }
    }
    change_documents(root, note, |all| {
        let text = session::rename_voices(&serde_json::to_string(all)?, &names)?;
        *all = serde_json::from_str(&text)?;
        Ok(())
    })?
}

/// Answers a question about a note from its transcript.
pub fn ask(cfg: &Config, writer: &Writer, note: &Path, question: &str) -> Result<serde_json::Value> {
    let transcript = session::read_transcript(&transcript_of(&cfg.output_dir, note)?)
        .context("This note has no transcript to look in")?;
    let lines = NoteEngine::new(cfg)?.build(&transcript.segments).transcript;
    study::answer(writer, &about(&transcript), &lines, question)
}

/// The text of a note, and what a model should know of its recording. A note without a transcript
/// has only the text.
fn material(cfg: &Config, note: &Path) -> Result<(String, String, Vec<session::Segment>)> {
    let text = std::fs::read_to_string(note).context("Cannot open this note")?;
    let transcript = transcript_of(&cfg.output_dir, note).and_then(|t| session::read_transcript(&t));
    Ok(match transcript {
        Ok(t) => (text, about(&t), NoteEngine::new(cfg)?.build(&t.segments).transcript),
        Err(_) => (text, String::new(), Vec::new()),
    })
}

/// Everything that is written without being asked for, by the names of the tools.
fn planned(style: Style) -> &'static [&'static str] {
    match style {
        Style::Meeting => &["email", "sheet"],
        Style::Exam | Style::Summary => &["sheet", "simple", "quiz"],
    }
}

/// The notes themselves, among the names of what is missing.
pub const NOTES: &str = "notes";

/// Whether enough was said for a model to write notes from. One that cannot be read counts as long
/// enough, so that the reason is told later.
pub fn is_long_enough(root: &Path, note: &Path) -> bool {
    let transcript = transcript_of(root, note).and_then(|t| session::read_transcript(&t));
    transcript.map_or(true, |t| study::is_enough(&t.segments))
}

/// The notes that miss something, newest first, and what. Notes that the user edited are left as
/// they are, and other documents are made from the notes of a model, not from the plain ones.
pub fn missing(root: &Path) -> Vec<(PathBuf, Vec<&'static str>)> {
    let miss = |e: Entry| {
        let note = root.join(&e.path);
        let transcript = transcript_of(root, &note).ok().filter(|t| t.is_file())?;
        let transcript = session::read_transcript(&transcript).ok()?;
        if (!e.exam && e.edited) || !study::is_enough(&transcript.segments) {
            return None;
        }
        if !e.exam {
            return Some((note, vec![NOTES]));
        }
        let have = documents(root, &note);
        let names: Vec<_> = planned(transcript.style).iter().copied().filter(|n| !have.contains_key(*n)).collect();
        (!names.is_empty()).then_some((note, names))
    };
    list(root, "").into_iter().filter(|e| e.note).filter_map(miss).collect()
}

/// Where the other documents of a note are kept.
fn documents_place(root: &Path, note: &Path) -> Result<PathBuf> {
    Ok(twin(root, note)?.with_extension("ai.json"))
}

/// What was made from a note besides its notes, by name.
pub fn documents(root: &Path, note: &Path) -> serde_json::Map<String, serde_json::Value> {
    let text = documents_place(root, note).and_then(|p| Ok(std::fs::read_to_string(p)?));
    text.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Makes one of them and keeps it with the note, in place of the last one with this name.
pub fn make_document(cfg: &Config, writer: &Writer, note: &Path, name: &str, wish: &str) -> Result<serde_json::Value> {
    let before = transcript_of(&cfg.output_dir, note).and_then(|t| session::read_transcript(&t));
    let before = before.map(|t| t.voices).unwrap_or_default();
    let mut made = match name {
        "quiz" => quiz(cfg, writer, note)?,
        _ => rework(cfg, writer, note, name, wish)?,
    };
    let names = renamed(&cfg.output_dir, note, &before);
    made = serde_json::from_str(&session::rename_voices(&made.to_string(), &names)?)?;
    made["wish"] = wish.into();
    // It may have been renamed or deleted in the meantime.
    if note.is_file() {
        change_documents(&cfg.output_dir, note, |all| all.insert(name.to_owned(), made.clone()))?;
    }
    Ok(made)
}

/// The page and the background work both write here, and neither may undo the other.
fn change_documents<T>(
    root: &Path,
    note: &Path,
    change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> T,
) -> Result<T> {
    static KEEPING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = KEEPING.lock().unwrap_or_else(|e| e.into_inner());
    let place = documents_place(root, note)?;
    std::fs::create_dir_all(place.parent().unwrap_or(root))?;
    // What cannot be read must not be taken for nothing and written over: it holds the user's marks.
    let mut all = match std::fs::read_to_string(&place) {
        Ok(text) => serde_json::from_str(&text).or_else(|e| {
            tracing::error!("{} is damaged, so it is put aside: {e}", place.display());
            std::fs::rename(&place, place.with_extension("damaged.json")).map(|()| Default::default())
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(e),
    }
    .with_context(|| format!("Cannot open {}", place.display()))?;
    let changed = change(&mut all);
    exporter::save(&place, &serde_json::to_string(&all)?)?;
    Ok(changed)
}

/// Keeps something of the user's with a note: their highlights under "marks", or a "star". `null`
/// takes it away.
pub fn keep(root: &Path, note: &Path, name: &str, value: &serde_json::Value) -> Result<()> {
    ensure!(matches!(name, "marks" | "star"), "Unknown name {name}");
    ensure!(note.is_file(), "This note is gone");
    change_documents(root, note, |all| match value.is_null() {
        true => all.remove(name),
        false => all.insert(name.to_owned(), value.clone()),
    })?;
    Ok(())
}

/// Days until a card comes back, by how many times in a row it was known.
const PAUSES: [i64; 7] = [0, 1, 3, 7, 16, 35, 80];

/// Everything there is to revise: questions with answers and terms with meanings, from the notes
/// and their quizzes. Each comes with the time when it is due, which is 0 for a new one.
pub fn all_cards(root: &Path) -> Vec<serde_json::Value> {
    let mut all = Vec::new();
    for entry in list(root, "").into_iter().filter(|e| e.note) {
        let note = root.join(&entry.path);
        let kept = documents(root, &note);
        let mut found = std::fs::read_to_string(&note).map(|t| cards(&t)).unwrap_or_default();
        for q in kept.get("quiz").and_then(|q| q["questions"].as_array()).into_iter().flatten() {
            let answer = q["answer"].as_u64().and_then(|n| q["options"][n as usize].as_str());
            if let (Some(question), Some(answer)) = (q["question"].as_str(), answer) {
                let why = q["why"].as_str().unwrap_or_default();
                found.push((question.to_owned(), format!("{answer}. {why}").replace("..", ".").trim().to_owned()));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for (front, back) in found.into_iter().filter(|(front, _)| seen.insert(front.clone())) {
            let state = kept.get("cards").map(|c| &c[&front]);
            all.push(serde_json::json!({
                "path": entry.path, "title": entry.title, "front": front, "back": back,
                "known": state.and_then(|s| s["known"].as_u64()).unwrap_or(0),
                "due": state.and_then(|s| s["due"].as_i64()).unwrap_or(0),
            }));
        }
    }
    all
}

/// How many cards the user has learned before and should see again by `now`.
pub fn due_cards(root: &Path, now: i64) -> usize {
    let is_due = |c: &serde_json::Value| c["due"].as_i64().is_some_and(|due| due > 0 && due <= now);
    all_cards(root).iter().filter(|c| is_due(c)).count()
}

/// Writes down whether a card was known, and returns when it is due again. `now` is in seconds.
pub fn rate_card(root: &Path, note: &Path, front: &str, known: bool, now: i64) -> Result<i64> {
    ensure!(note.is_file(), "This note is gone");
    change_documents(root, note, |all| {
        let cards = all.entry("cards").or_insert_with(|| serde_json::json!({}));
        if !cards.is_object() {
            *cards = serde_json::json!({});
        }
        let before = cards[front]["known"].as_u64().unwrap_or(0) as usize;
        let times = if known { (before + 1).min(PAUSES.len() - 1) } else { 0 };
        let due = now + PAUSES[times] * 24 * 60 * 60;
        cards[front] = serde_json::json!({ "known": times, "due": due });
        due
    })
}

/// Has something else made from a note: a cheat sheet, an email, a translation.
fn rework(cfg: &Config, writer: &Writer, note: &Path, tool: &str, wish: &str) -> Result<serde_json::Value> {
    let (notes, about, transcript) = material(cfg, note)?;
    let (text, model) = match tool {
        "translate" => study::translate(writer, &notes, wish)?,
        _ => study::rework(writer, &about, &notes, &transcript, tool, wish)?,
    };
    Ok(serde_json::json!({ "text": text, "model": model }))
}

fn quiz(cfg: &Config, writer: &Writer, note: &Path) -> Result<serde_json::Value> {
    let (notes, about, transcript) = material(cfg, note)?;
    let (questions, model) = study::quiz(writer, &about, &notes, &transcript)?;
    Ok(serde_json::json!({ "questions": questions, "model": model }))
}

/// Answers a question from all notes.
pub fn ask_all(cfg: &Config, writer: &Writer, question: &str) -> Result<serde_json::Value> {
    let root = &cfg.output_dir;
    let notes: Vec<_> = list(root, "")
        .into_iter()
        .filter(|e| e.note)
        .filter_map(|e| {
            let text = std::fs::read_to_string(root.join(&e.path)).ok()?;
            Some((e.path, e.title, text))
        })
        .collect();
    ensure!(!notes.is_empty(), "There are no notes yet");
    study::answer_from_all(writer, &notes, question)
}

/// Adds a text as a note of its own, in the folder of another one. Returns its place.
pub fn add(beside: &Path, title: &str, text: &str) -> Result<PathBuf> {
    ensure!(!text.trim().is_empty(), "There is nothing to save");
    let stem = session::file_name(title);
    let names = std::iter::once(stem.clone()).chain((2..).map(|n| format!("{stem} ({n})")));
    let mut places = names.map(|name| beside.with_file_name(format!("{name}.md")));
    let place = places.find(|p| !p.exists()).context("No free name")?;
    let has_title = text.trim_start().starts_with("# ");
    let title = if has_title { String::new() } else { format!("# {}\n\n", exporter::one_line(title)) };
    exporter::save(&place, &format!("{title}{}\n", text.trim()))?;
    Ok(place)
}

/// A note in another form: "vtt" and "srt" for subtitles, "cards" for a table that Anki and other flashcard
/// apps can import. "md" is the note as it is.
pub fn export(root: &Path, note: &Path, form: &str) -> Result<String> {
    let markdown = std::fs::read_to_string(note).context("Cannot open this note")?;
    match form {
        "md" => Ok(markdown),
        "srt" | "vtt" => {
            let transcript = session::read_transcript(&transcript_of(root, note)?)
                .context("This note has no transcript to make subtitles from")?;
            Ok(subtitles(&transcript.segments, form == "vtt"))
        }
        "cards" => {
            let cards = cards(&markdown);
            ensure!(!cards.is_empty(), "There are no questions or definitions in this note");
            let cell = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
            // The mark at the start makes Excel read it as UTF-8.
            Ok(cards.iter().fold("\u{feff}".to_owned(), |csv, (front, back)| {
                csv + &format!("{},{}\r\n", cell(front), cell(back))
            }))
        }
        _ => bail!("Unknown form {form}"),
    }
}

/// Web players read the same with a first line, and points in the times.
fn subtitles(segments: &[session::Segment], web: bool) -> String {
    let point = if web { '.' } else { ',' };
    let time = |seconds: f64| {
        let ms = (seconds.max(0.0) * 1000.0).round() as u64;
        let (s, ms) = (ms / 1000, ms % 1000);
        format!("{:02}:{:02}:{:02}{point}{ms:03}", s / 3600, s / 60 % 60, s % 60)
    };
    let mut srt = if web { "WEBVTT\n\n".to_owned() } else { String::new() };
    for (n, s) in segments.iter().enumerate() {
        srt += &format!("{}\n{} --> {}\n{}\n\n", n + 1, time(s.start), time(s.end), s.text);
    }
    srt
}

/// Questions with answers and terms with meanings.
fn cards(markdown: &str) -> Vec<(String, String)> {
    let plain = |text: &str| text.replace("**", "").replace('`', "").replace("&lt;", "<");
    let mut cards = Vec::new();
    let mut question = None;
    for line in markdown.lines().take_while(|l| !l.starts_with("<details>")) {
        if let Some(answer) = line.strip_prefix("  - ") {
            cards.extend(question.take().map(|q| (q, plain(answer))));
            continue;
        }
        question = line.strip_prefix("- **").and_then(|l| l.strip_suffix("**")).map(plain);
        let definition = line.strip_prefix("- `[").and_then(|l| l.split_once("]` **"));
        if let Some((term, meaning)) = definition.and_then(|(_, l)| l.split_once("**: ")) {
            cards.push((plain(term), plain(meaning)));
        }
    }
    cards
}

/// Puts the title of the present note on its new version, because the user may have chosen it.
fn keep_title(note: &Path, fresh: String) -> Result<String> {
    let old = std::fs::read_to_string(note).context("Cannot open this note")?;
    let title = old.lines().find(|l| l.starts_with("# "));
    Ok(match (title, fresh.split_once('\n')) {
        (Some(title), Some((_, rest))) => format!("{title}\n{rest}"),
        _ => fresh,
    })
}

/// Makes a note again from its transcript, keeping a title the user chose. Replaces their edits.
pub fn rewrite(cfg: &Config, note: &Path) -> Result<()> {
    let root = &cfg.output_dir;
    let transcript = session::read_transcript(&transcript_of(root, note)?)
        .context("This note has no transcript to work from")?;
    write_with_twin(root, note, &keep_title(note, render(cfg, &transcript)?)?)
}

/// Renames a note, or moves it to another folder, and returns its new place. Its transcript is
/// copied along, because the original is what lets the same video continue later.
pub fn relocate(root: &Path, note: &Path, folder: &str, name: &str) -> Result<PathBuf> {
    ensure!(!name.trim().is_empty(), "Give the note a name");
    let folder: PathBuf =
        folder.split(['/', '\\']).filter(|f| !f.trim().is_empty()).map(session::file_name).collect();
    let target = root.join(folder).join(format!("{}.md", session::file_name(name)));
    // Its video goes along, unless that belongs to an earlier version of the note.
    let video = Some(note.with_extension("mp4")).filter(|v| v.is_file());
    let target_video = target.with_extension("mp4");
    let same_file = target.to_string_lossy().to_lowercase() == note.to_string_lossy().to_lowercase();
    let taken = target.exists() || (video.is_some() && target_video.exists());
    if is_video(note) {
        let same_file = target_video.to_string_lossy().to_lowercase() == note.to_string_lossy().to_lowercase();
        ensure!(same_file || !taken, "There is already something with this name in that folder");
        std::fs::create_dir_all(target.parent().unwrap_or(root))?;
        std::fs::rename(note, &target_video)?;
        let _ = std::fs::remove_dir(note.parent().unwrap_or(root));
        return Ok(target_video);
    }
    if taken && !same_file {
        bail!("There is already a note with this name in that folder");
    }
    let text = std::fs::read_to_string(note).context("Cannot open this note")?;
    let (old_twin, new_twin) = (twin(root, note)?, twin(root, &target)?);
    let (old_transcript, new_transcript) = (transcript_of(root, note)?, transcript_of(root, &target)?);
    std::fs::create_dir_all(target.parent().unwrap_or(root))?;
    std::fs::create_dir_all(new_twin.parent().unwrap_or(root))?;
    if old_transcript.exists() && !new_transcript.exists() {
        std::fs::copy(&old_transcript, &new_transcript)?;
    }
    let documents = documents_place(root, note)?;
    if documents.exists() && !same_file {
        std::fs::rename(&documents, documents_place(root, &target)?)?;
    }
    if let Some(original) = original_of(note).filter(|o| o.file_stem() == note.file_stem()) {
        std::fs::rename(&original, target.with_extension(documents::kind(&original)))
            .context("The document is in use, close it first")?;
    }
    if let Some(video) = video {
        std::fs::rename(video, &target_video).context("The video is in use, close other players first")?;
    }
    std::fs::rename(note, &target)?;
    // The title is part of the text, in the twin too, so that a rename is not taken for an edit.
    let title = name.split_whitespace().collect::<Vec<_>>().join(" ").replace('<', "&lt;");
    let retitle = |text: &str| match text.split_once('\n') {
        Some((first, rest)) if first.starts_with("# ") => format!("# {title}\n{rest}"),
        _ => format!("# {title}\n\n{text}"),
    };
    exporter::save(&target, &retitle(&text))?;
    if let Ok(original) = std::fs::read_to_string(&old_twin) {
        exporter::save(&new_twin, &retitle(&original))?;
        if !same_file {
            std::fs::remove_file(&old_twin)?;
        }
    }
    // Folders that are left empty go away. This fails, as it should, when they are not.
    let _ = std::fs::remove_dir(note.parent().unwrap_or(root));
    Ok(target)
}

/// Moves a note with its video, its twin and its transcript to the Recycle Bin, or a video alone.
pub fn recycle(root: &Path, note: &Path) -> Result<()> {
    ensure!(note.is_file(), "This is gone already");
    let mut files = vec![note.to_owned(), twin(root, note)?, note.with_extension("mp4"), documents_place(root, note)?];
    if is_video(note) {
        files.truncate(1);
        return recycle_files(root, note, &files);
    }
    // An "(updated)" note shares its transcript with the first one.
    let transcript = transcript_of(root, note)?;
    if !note.file_stem().is_some_and(|s| s.to_string_lossy().contains(" (updated")) {
        files.push(transcript);
        files.extend(original_of(note));
    }
    recycle_files(root, note, &files)
}

fn recycle_files(root: &Path, note: &Path, files: &[PathBuf]) -> Result<()> {
    let mut list: Vec<u16> = Vec::new();
    for file in files.iter().filter(|f| f.exists()) {
        list.extend(file.display().to_string().replace('/', "\\").encode_utf16());
        list.push(0);
    }
    list.push(0);
    use windows_sys::Win32::UI::Shell::*;
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: list.as_ptr(),
        pTo: std::ptr::null(),
        // Windows asks first about files that are too large for the Recycle Bin.
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI)
            as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `list` is a double-NUL-terminated list of paths that outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    ensure!(code == 0 && !note.exists(), "Windows could not move it to the Recycle Bin");
    let _ = std::fs::remove_dir(note.parent().unwrap_or(root));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_and_searches_notes() {
        let root = std::env::temp_dir().join(format!("lecturenexus-lib-{}", std::process::id()));
        std::fs::create_dir_all(root.join("CS Channel")).unwrap();
        std::fs::create_dir_all(root.join("transcripts/CS Channel")).unwrap();
        std::fs::write(root.join("transcripts/CS Channel/x.md"), "# not a note").unwrap();
        std::fs::write(
            root.join("CS Channel/Trees.md"),
            "# Trees &lt;1>\n- **Duration:** 9m 05s | **Model:** m\n\n## K Key Concepts & Terms\n- `B-Tree`, `node`\n\n\
             ## C Callouts\n- `[01:05]` important\n\n## D Definitions & Formulas\n- `[1:00:00]` is\n\n\
             <details>\n- `[1:00:09]` bye\n</details>\n",
        )
        .unwrap();
        let all = list(&root, "");
        assert_eq!(all.len(), 1);
        let e = &all[0];
        assert_eq!((e.path.as_str(), e.title.as_str()), ("CS Channel/Trees.md", "Trees <1>"));
        assert_eq!((e.folder.as_str(), e.duration.as_str()), ("CS Channel", "9m 05s"));
        assert_eq!(e.terms, ["B-Tree", "node"]);
        assert_eq!((&e.callouts[..], &e.definitions[..], e.length), (&[65][..], &[3600][..], 3609));
        assert_eq!(list(&root, "IMPORTANT channel").len(), 1);
        assert!(list(&root, "important graph").is_empty());
        std::fs::create_dir_all(root.join("CS Channel/Extra")).unwrap();
        std::fs::write(root.join("CS Channel/Extra/mine.md"), "my own note").unwrap();
        assert_eq!(list(&root, "own")[0].path, "CS Channel/Extra/mine.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn notes_become_flashcards_and_subtitles() {
        let note = "# x\n## 📖 Definitions & Formulas\n- `[00:40]` **Heap**: a \"tree\" with `n` nodes\n\
            ## Q\n- **What is &lt;T>?**\n  - A type.\n- **Lost**\n- `[00:41]` no card\n<details>\n- `[00:40]` **no**: x\n";
        let expected = [("Heap", "a \"tree\" with n nodes"), ("What is <T>?", "A type.")];
        assert_eq!(cards(note), expected.map(|(a, b)| (a.to_owned(), b.to_owned())));
        let line = session::Segment { start: 3661.5, end: 3663.0, text: "hi".into() };
        assert_eq!(subtitles(&[line], false), "1\n01:01:01,500 --> 01:01:03,000\nhi\n\n");
        assert_eq!(line_time("- [x] `[01:05]` done"), Some(65));
    }

    #[test]
    fn documents_become_notes_with_pages() {
        let root = std::env::temp_dir().join(format!("lecturenexus-doc-{}", std::process::id()));
        let cfg = Config { output_dir: root.join("notes"), ..Config::parse("").unwrap() };
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Heaps.txt");
        let line = "A heap is defined as a tree in which every parent is smaller than its children.\n";
        std::fs::write(&file, line.repeat(90)).unwrap();
        let note = add_document(&cfg, &file, &|_| {}).unwrap();
        assert!(note.ends_with("Documents/Heaps.md"));
        let text = std::fs::read_to_string(&note).unwrap();
        assert!(text.contains("- **Length:** 3 pages") && text.contains("- `[p. 1]` A heap is defined"), "{text}");
        assert!(!text.contains("[01:") && text.contains("<summary>Text of the document</summary>"));
        let again = add_document(&cfg, &file, &|_| {}).unwrap();
        assert!(again.ends_with("Documents/Heaps (2).md"));
        let entry = list(&cfg.output_dir, "").into_iter().find(|e| e.path.ends_with("Heaps.md")).unwrap();
        assert!(entry.duration == "3 pages" && entry.length >= 180 && !entry.edited, "{entry:?}");
        assert!(missing(&cfg.output_dir).iter().any(|(n, _)| *n == note), "a model writes better notes");
        // The document goes where the note goes.
        std::fs::write(note.with_extension("pdf"), "%PDF").unwrap();
        let moved = relocate(&cfg.output_dir, &note, "Books", "Trees").unwrap();
        assert!(original_of(&moved).unwrap().ends_with("Books/Trees.pdf"));
        // Marks that cannot be read are never replaced by nothing.
        let place = documents_place(&cfg.output_dir, &moved).unwrap();
        std::fs::write(&place, "{ damaged").unwrap();
        keep(&cfg.output_dir, &moved, "star", &true.into()).unwrap();
        assert_eq!(std::fs::read_to_string(place.with_extension("damaged.json")).unwrap(), "{ damaged");
        std::fs::remove_file(&place).unwrap();
        std::fs::create_dir(&place).unwrap();
        assert!(keep(&cfg.output_dir, &moved, "star", &true.into()).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn voices_get_names_everywhere() {
        let root = std::env::temp_dir().join(format!("lecturenexus-names-{}", std::process::id()));
        let cfg = Config { output_dir: root.clone(), ..Config::parse("").unwrap() };
        let mut session = Session::open(&root, None, Style::Meeting, chrono::Local::now(), 0.0).unwrap();
        let said = ["Good morning everyone, let us start with the budget.", "Thank you. We decided to keep the plan for the new website.", "Agreed, that is decided."];
        let said = said.iter().enumerate().map(|(i, t)| session::Segment { start: i as f64 * 4.0, end: i as f64 * 4.0 + 4.0, text: (*t).into() });
        let who = |s: &session::Segment| Some(format!("Speaker {}", s.start as usize / 4 % 2 + 1));
        session.append(said.collect(), false, false, who).unwrap();
        let note = session.notes_path.clone();
        let transcript = session::read_transcript(&transcript_of(&root, &note).unwrap()).unwrap();
        save_generated(&root, &note, &render(&cfg, &transcript).unwrap()).unwrap();
        let found = voices(&root, &note);
        assert!(found.len() == 2 && found[0]["share"] == 67.0 && found[1]["name"] == "Speaker 2", "{found:?}");
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        name_voices(&root, &note, &[pair("Speaker 2", " Asha  Rao "), pair("Speaker 1", "")]).unwrap();
        let text = std::fs::read_to_string(&note).unwrap();
        assert!(text.contains("Asha Rao: Thank you") && text.contains("Asha Rao: We decided to keep") && !text.contains("Speaker 2") && text.contains("Speaker 1: Good"), "{text}");
        assert!(!is_edited(&root, &note));
        assert_eq!(renamed(&root, &note, &transcript.voices), [pair("Speaker 2", "Asha Rao")]);
        assert!(name_voices(&root, &note, &[pair("Speaker 1", "a: b")]).is_err());
        drop(session);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths_cannot_leave_the_notes_folder() {
        let root = Path::new("C:/notes");
        assert!(resolve(root, "A/b.md").is_ok());
        for bad in ["../b.md", "A/../../b.md", "C:/x.md", "/x.md", "A/b.exe", "\\\\srv\\x.md"] {
            assert!(resolve(root, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn edits_survive_and_notes_can_be_rewritten_and_moved() {
        let root = std::env::temp_dir().join(format!("lecturenexus-edit-{}", std::process::id()));
        let cfg = Config { output_dir: root.clone(), ..Config::parse("").unwrap() };
        let video = crate::media::Video { title: "Trees".into(), author: "CS".into() };
        let mut session =
            session::Session::open(&root, Some(video), Style::Exam, chrono::Local::now(), 0.0).unwrap();
        let text = "A heap is a tree. Remember that the root is the largest.".to_owned();
        session.append(vec![session::Segment { start: 0.0, end: 9.0, text }], false, true, |_| None).unwrap();
        let note = session.notes_path.clone();
        assert_eq!(save_generated(&root, &note, "# Trees\nv1").unwrap(), note);
        assert_eq!(save_generated(&root, &note, "# Trees\nv2").unwrap(), note, "not edited yet");

        save_edited(&note, "# Trees\nv2", "# Trees\nmine").unwrap();
        assert!(save_edited(&note, "# Trees\nv2", "# Trees\nlate").is_err());
        assert!(is_edited(&root, &note));
        let beside = save_generated(&root, &note, "# Trees\nv3").unwrap();
        assert!(beside.ends_with("CS/Trees (updated).md"));
        assert_eq!(save_generated(&root, &note, "# Trees\nv4").unwrap(), beside);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "# Trees\nmine");

        // The other documents go where the note goes.
        exporter::save(&documents_place(&root, &note).unwrap(), r#"{"sheet":{"text":"short"}}"#).unwrap();
        let moved = relocate(&root, &note, "Exam/../DSA", "Heaps: all").unwrap();
        assert_eq!(documents(&root, &moved)["sheet"]["text"], "short");
        // So does what the user adds, and it leaves the documents alone.
        keep(&root, &moved, "star", &true.into()).unwrap();
        keep(&root, &moved, "marks", &serde_json::json!([{ "quote": "root" }])).unwrap();
        assert!(keep(&root, &moved, "sheet", &true.into()).is_err());
        let entry = list(&root, "").into_iter().find(|e| root.join(&e.path) == moved).unwrap();
        assert!(entry.starred && entry.marks == 1);
        keep(&root, &moved, "star", &serde_json::Value::Null).unwrap();
        assert!(!documents(&root, &moved).contains_key("star") && documents(&root, &moved).contains_key("sheet"));
        let day = 24 * 60 * 60;
        assert_eq!(rate_card(&root, &moved, "Heap?", true, 100).unwrap(), 100 + day);
        assert_eq!(rate_card(&root, &moved, "Heap?", true, 100).unwrap(), 100 + 3 * day);
        assert_eq!(rate_card(&root, &moved, "Heap?", false, 100).unwrap(), 100);
        assert!(documents(&root, &note).is_empty());
        assert!(moved.ends_with("Exam/Untitled/DSA/Heaps all.md"), "{moved:?}");
        assert!(relocate(&root, &moved, "CS", "Trees (updated)").is_err(), "name is taken");
        rewrite(&cfg, &moved).unwrap();
        let text = std::fs::read_to_string(&moved).unwrap();
        assert!(text.starts_with("# Heaps: all\n") && text.contains("the root is the largest"));
        assert!(!is_edited(&root, &moved));
        // Plain notes wait for a model, and its notes for the other documents.
        let wanted = |note: &Path| missing(&root).into_iter().find(|(n, _)| n == note).map(|(_, names)| names);
        assert_eq!(wanted(&moved), None, "too little was said");
        let text = "Every insertion bubbles up and takes logarithmic time. ".repeat(6);
        let transcript = transcript_of(&root, &moved).unwrap();
        let mut lines = std::fs::read_to_string(&transcript).unwrap();
        lines.push_str(&format!("[9.00 --> 30.00] {text}\n"));
        std::fs::write(&transcript, lines).unwrap();
        assert_eq!(wanted(&moved), Some(vec![NOTES]));
        write_with_twin(&root, &moved, "# Heaps\n- **Written by:** m\n\n## A\n- b\n").unwrap();
        assert_eq!(wanted(&moved), Some(vec!["simple", "quiz"]));
        let quiz = r#"{"sheet":{},"simple":{},"quiz":{"questions":[{"question":"Q?","options":["a","b"],"answer":1,"why":"So."}]},"cards":{"Q?":{"known":2,"due":7}}}"#;
        exporter::save(&documents_place(&root, &moved).unwrap(), quiz).unwrap();
        let card = &all_cards(&root)[0];
        assert!(card["front"] == "Q?" && card["back"] == "b. So." && card["due"] == 7, "{card}");
        assert_eq!(wanted(&moved), None);
        assert_eq!((due_cards(&root, 6), due_cards(&root, 7)), (0, 1));
        drop(session);
        std::fs::remove_dir_all(root).unwrap();
    }
}
