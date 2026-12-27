//! The notes folder: listing, editing, and keeping what the user wrote safe.
//!
//! Each note has a twin in the transcripts folder that holds it exactly as the app wrote it. A note
//! that differs from its twin was edited, and is never overwritten by a recording.

use crate::config::{Config, Style};
use crate::connect::writer::Writer;
use crate::nlp::{NoteEngine, exporter};
use crate::session::{self, TRANSCRIPTS, Transcript};
use crate::study;
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::path::{Component, Path, PathBuf};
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
    /// Written by a language model, not only picked from the transcript.
    pub exam: bool,
    pub edited: bool,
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
            if path.extension().is_none_or(|e| e != "md") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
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
    let modified = path.metadata().and_then(|m| m.modified()).ok();
    let modified = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    let section = |heading: &'static str| {
        text.lines()
            .skip_while(move |l| !(l.starts_with("## ") && l.contains(heading)))
            .skip(1)
            .take_while(|l| !l.starts_with("## ") && !l.starts_with("<details>"))
    };
    let times = |heading: &'static str| section(heading).filter_map(line_time).collect::<Vec<u64>>();
    let field = |name: &str| {
        let rest = text.split_once(name)?.1;
        Some(rest.split(['|', '\n']).next()?.trim().to_owned())
    };
    Entry {
        path: relative.to_string_lossy().replace('\\', "/"),
        title: text
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .map(|t| t.replace("&lt;", "<"))
            .unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned()),
        folder: relative.parent().unwrap_or(relative).to_string_lossy().replace('\\', "/"),
        modified: modified.unwrap_or_default().as_secs(),
        duration: field("**Duration:**").unwrap_or_default(),
        terms: section("Key Concepts")
            .flat_map(|l| l.split('`').skip(1).step_by(2))
            .map(str::to_owned)
            .collect(),
        callouts: [times("Callouts"), times("Decisions"), times("Action Items")].concat(),
        definitions: times("Definitions"),
        exam: study::is_written_by_model(text),
        edited: is_edited(root, path),
        length: text.lines().filter_map(line_time).max().unwrap_or(0),
    }
}

/// The time of a "- `[MM:SS]` text" line, in seconds. It may have a box to tick.
fn line_time(line: &str) -> Option<u64> {
    let line = &line.replacen("- [ ] ", "- ", 1).replacen("- [x] ", "- ", 1);
    let (time, _) = line.strip_prefix("- `[")?.split_once(']')?;
    time.split(':').try_fold(0, |total, part| Some(total * 60 + part.parse::<u64>().ok()?))
}

/// Resolves a path sent by the window, refusing anything outside the notes folder.
pub fn resolve(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_)))
            && path.extension().is_some_and(|e| e == "md"),
        "Not a notes file: {relative}"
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
    }
}

pub fn render(cfg: &Config, transcript: &Transcript) -> Result<String> {
    Ok(exporter::render(&header(transcript), &NoteEngine::new(cfg)?.build(&transcript.segments)))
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
    let fresh = study::render(&header(&transcript), &model, &guide, &lines);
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
    if transcript.segments.iter().any(|s| s.text.starts_with("Me: ")) {
        about += "\"Me:\" marks the person who recorded this, and \"Others:\" everyone else.\n";
    }
    about
}

/// Answers a question about a note from its transcript.
pub fn ask(cfg: &Config, writer: &Writer, note: &Path, question: &str) -> Result<serde_json::Value> {
    let transcript = session::read_transcript(&transcript_of(&cfg.output_dir, note)?)
        .context("This note has no transcript to look in")?;
    let lines = NoteEngine::new(cfg)?.build(&transcript.segments).transcript;
    study::answer(writer, &about(&transcript), &lines, question)
}

/// A note in another form: "srt" for subtitles, "cards" for a table that Anki and other flashcard
/// apps can import. "md" is the note as it is.
pub fn export(root: &Path, note: &Path, form: &str) -> Result<String> {
    let markdown = std::fs::read_to_string(note).context("Cannot open this note")?;
    match form {
        "md" => Ok(markdown),
        "srt" => {
            let transcript = session::read_transcript(&transcript_of(root, note)?)
                .context("This note has no transcript to make subtitles from")?;
            Ok(subtitles(&transcript.segments))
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

fn subtitles(segments: &[session::Segment]) -> String {
    let time = |seconds: f64| {
        let ms = (seconds.max(0.0) * 1000.0).round() as u64;
        let (s, ms) = (ms / 1000, ms % 1000);
        format!("{:02}:{:02}:{:02},{ms:03}", s / 3600, s / 60 % 60, s % 60)
    };
    let mut srt = String::new();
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
    let same_file = target.to_string_lossy().to_lowercase() == note.to_string_lossy().to_lowercase();
    if target.exists() && !same_file {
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

/// Moves a note, its twin and its transcript to the Recycle Bin.
pub fn recycle(root: &Path, note: &Path) -> Result<()> {
    ensure!(note.is_file(), "This note is gone already");
    let mut files = vec![note.to_owned(), twin(root, note)?];
    // An "(updated)" note shares its transcript with the first one.
    let transcript = transcript_of(root, note)?;
    if !note.file_stem().is_some_and(|s| s.to_string_lossy().contains(" (updated")) {
        files.push(transcript);
    }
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
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `list` is a double-NUL-terminated list of paths that outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    ensure!(code == 0 && !note.exists(), "Windows could not move the note to the Recycle Bin");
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
        assert_eq!(subtitles(&[line]), "1\n01:01:01,500 --> 01:01:03,000\nhi\n\n");
        assert_eq!(line_time("- [x] `[01:05]` done"), Some(65));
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

        let moved = relocate(&root, &note, "Exam/../DSA", "Heaps: all").unwrap();
        assert!(moved.ends_with("Exam/Untitled/DSA/Heaps all.md"), "{moved:?}");
        assert!(relocate(&root, &moved, "CS", "Trees (updated)").is_err(), "name is taken");
        rewrite(&cfg, &moved).unwrap();
        let text = std::fs::read_to_string(&moved).unwrap();
        assert!(text.starts_with("# Heaps: all\n") && text.contains("the root is the largest"));
        assert!(!is_edited(&root, &moved));
        drop(session);
        std::fs::remove_dir_all(root).unwrap();
    }
}
