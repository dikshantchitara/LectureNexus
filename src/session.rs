use crate::config::Style;
use crate::media::Video;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use regex::Regex;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const HEADER: &str = "# LectureNexus transcript ";
const HEADER_TIME: &str = "%Y-%m-%d %H:%M:%S";
const TITLE: &str = "# Title: ";
const AUTHOR: &str = "# From: ";
const KIND: &str = "# Kind: ";
const MARK: &str = "# Mark: ";
const VOICE: &str = "# Voice: ";
const PAGES: &str = "# Pages: ";
/// Where raw transcripts live inside the notes folder.
pub const TRANSCRIPTS: &str = "transcripts";

/// The folder for recordings without a known video, and the word for them in file names.
fn place(style: Style) -> (&'static str, &'static str) {
    match style {
        Style::Exam => ("Other lectures", "lecture"),
        Style::Meeting => ("Meetings", "meeting"),
        Style::Summary => ("Other recordings", "recording"),
    }
}

/// The transcript's file stem for a note named by date.
pub fn transcript_stem(note: &str) -> String {
    [Style::Exam, Style::Meeting, Style::Summary].into_iter().fold(note.to_owned(), |name, style| {
        name.replace(&format!("_{}_notes", place(style).1), "_transcript")
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    /// Seconds into the video, or into the recording when there is no known video.
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// One document: a video, or one recording without a known video. Its transcript is kept in
/// memory and mirrored to a text file as it grows.
pub struct Session {
    pub started: DateTime<Local>,
    pub video: Option<Video>,
    pub style: Style,
    /// In time order.
    pub segments: Vec<Segment>,
    /// Moments that the user marked, in seconds.
    pub marks: Vec<f64>,
    /// Seconds of audio that were lost.
    pub skipped: f64,
    pub notes_path: PathBuf,
    /// The notes folder this session files under.
    pub root: PathBuf,
    /// Added to the recording clock when the player reports no position.
    offset: f64,
    /// The last words added, to spot text repeated by overlapping chunks.
    tail: String,
    /// Everyone who was heard, in the order of their first words.
    pub voices: Vec<String>,
    /// Who spoke last, if that is known.
    speaker: Option<String>,
    backup: File,
}

impl Session {
    /// Opens the document for `video`, continuing it if it was started earlier.
    /// `clock` is the current recording time.
    pub fn open(
        output_dir: &Path,
        video: Option<Video>,
        style: Style,
        started: DateTime<Local>,
        clock: f64,
    ) -> Result<Self> {
        let Some(video) = video else {
            return Self::open_untitled(output_dir, style, started, clock);
        };
        let folder = &folder_of(&video);
        let name = file_name(&video.title);
        let notes_path = output_dir.join(folder).join(format!("{name}.md"));
        let backup_path = output_dir.join(TRANSCRIPTS).join(folder).join(format!("{name}.txt"));
        let earlier = if backup_path.exists() { read_transcript(&backup_path).ok() } else { None };
        let is_new = !backup_path.exists();
        let mut session =
            Self::create(output_dir, notes_path, &backup_path, Some(video), style, started)?;
        if is_new {
            session.write_header()?;
        }
        if let Some(earlier) = earlier {
            session.started = earlier.started;
            session.segments = earlier.segments;
            session.marks = earlier.marks;
            session.voices = earlier.voices;
        }
        session.offset = session.end() - clock;
        Ok(session)
    }

    fn open_untitled(
        output_dir: &Path,
        style: Style,
        started: DateTime<Local>,
        clock: f64,
    ) -> Result<Self> {
        let (folder, word) = place(style);
        let stamp = started.format("%Y-%m-%d_%H-%M");
        // Two recordings can start in the same minute. Never mix them up.
        for n in 1.. {
            let suffix = if n == 1 { String::new() } else { format!("_{n}") };
            let notes_path =
                output_dir.join(folder).join(format!("{stamp}_{word}_notes{suffix}.md"));
            let backup_path = output_dir
                .join(TRANSCRIPTS)
                .join(folder)
                .join(format!("{stamp}_transcript{suffix}.txt"));
            let video = notes_path.with_extension("mp4");
            if !notes_path.exists() && !backup_path.exists() && !video.exists() {
                let mut session =
                    Self::create(output_dir, notes_path, &backup_path, None, style, started)?;
                session.offset = -clock;
                session.write_header()?;
                return Ok(session);
            }
        }
        unreachable!()
    }

    fn create(
        root: &Path,
        notes_path: PathBuf,
        backup_path: &Path,
        video: Option<Video>,
        style: Style,
        started: DateTime<Local>,
    ) -> Result<Self> {
        for path in [notes_path.as_path(), backup_path] {
            let dir = path.parent().unwrap_or(path);
            std::fs::create_dir_all(dir)
                .with_context(|| format!("Cannot create {}", dir.display()))?;
        }
        let backup = OpenOptions::new()
            .append(true)
            .create(true)
            .open(backup_path)
            .with_context(|| format!("Cannot write {}", backup_path.display()))?;
        Ok(Self {
            started,
            video,
            style,
            segments: Vec::new(),
            marks: Vec::new(),
            skipped: 0.0,
            notes_path,
            root: root.to_owned(),
            offset: 0.0,
            tail: String::new(),
            voices: Vec::new(),
            speaker: None,
            backup,
        })
    }

    fn write_header(&mut self) -> Result<()> {
        writeln!(self.backup, "{HEADER}{}", self.started.format(HEADER_TIME))?;
        if let Some(v) = &self.video {
            let line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            writeln!(self.backup, "{TITLE}{}\n{AUTHOR}{}", line(&v.title), line(&v.author))?;
        }
        if self.style != Style::Exam {
            let style = serde_json::to_value(self.style)?;
            writeln!(self.backup, "{KIND}{}", style.as_str().unwrap_or_default())?;
        }
        Ok(())
    }

    /// Remembers a moment by its recording time, or its place in the video that plays.
    pub fn mark(&mut self, at: f64, in_video: Option<f64>) -> Result<()> {
        let at = in_video.unwrap_or((at + self.offset).max(0.0));
        self.marks.push(at);
        writeln!(self.backup, "{MARK}{at:.2}").context("Cannot write the transcript backup")
    }

    /// Notes that this is a document with so many pages, and no recording.
    pub fn set_pages(&mut self, pages: usize) -> Result<()> {
        writeln!(self.backup, "{PAGES}{pages}").context("Cannot write the text of the document")
    }

    pub fn end(&self) -> f64 {
        self.segments.iter().fold(0.0, |end, s| s.end.max(end))
    }

    /// Adds one chunk's segments and returns them with their final times.
    /// `overlaps` means the chunk starts with audio that was already transcribed.
    /// `on_video_clock` means the times are already positions in the video.
    /// `speaker` names who says a segment, which is written down when it changes.
    pub fn append(
        &mut self,
        mut new: Vec<Segment>,
        overlaps: bool,
        on_video_clock: bool,
        mut speaker: impl FnMut(&Segment) -> Option<String>,
    ) -> Result<Vec<Segment>> {
        if overlaps {
            let tail: Vec<&str> = self.tail.split_whitespace().collect();
            drop_repeated_words(&tail, &mut new);
        }
        if let Some(last) = new.last() {
            self.tail = last.text.clone();
        }
        for s in &mut new {
            let who = speaker(s);
            if let Some(name) = who.as_ref().filter(|_| who != self.speaker) {
                s.text = format!("{name}: {}", s.text);
                if !self.voices.contains(name) {
                    self.voices.push(name.clone());
                    writeln!(self.backup, "{VOICE}{name}").context("Cannot write the transcript backup")?;
                }
                self.speaker = who;
            }
            if !on_video_clock {
                s.start += self.offset;
                s.end += self.offset;
            }
        }
        // Kept in memory first, so a full disk costs the backup but not the notes.
        for s in &new {
            insert(&mut self.segments, s.clone());
        }
        for s in &new {
            writeln!(self.backup, "[{:.2} --> {:.2}] {}", s.start, s.end, s.text)
                .context("Cannot write the transcript backup")?;
        }
        Ok(new)
    }
}

/// The folder for what belongs to a known video.
fn folder_of(video: &Video) -> String {
    if video.author.is_empty() { "Other videos".to_owned() } else { file_name(&video.author) }
}

/// Changes the title if there are files with this name already, because phones and call apps reuse
/// names like "recording", and one must never replace another.
pub fn unique(root: &Path, video: Video) -> Video {
    // Room for the number, because long names are cut.
    let stem: String = video.title.chars().take(90).collect();
    let folder = folder_of(&video);
    let taken = |title: &str| {
        let name = file_name(title);
        let transcript = root.join(TRANSCRIPTS).join(&folder).join(format!("{name}.txt"));
        let there = |ending| root.join(&folder).join(format!("{name}.{ending}")).exists();
        there("md") || there("mp4") || transcript.exists()
    };
    let mut titles = (2..).map(|n| format!("{stem} ({n})"));
    let title = Some(stem.clone()).filter(|t| !taken(t));
    let title = title.or_else(|| titles.find(|t| !taken(t))).unwrap_or(stem);
    Video { title, ..video }
}

/// A title for people. Recordings without one are filed as "2026-12-28_09-30_lecture".
pub fn title_of(stem: &str) -> String {
    let dated = || {
        let (stamp, word) = stem.split_at_checked(16)?;
        let time = NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d_%H-%M").ok()?;
        let word = word.strip_prefix('_')?.replace('_', " ");
        let mut letters = word.chars();
        let first = letters.next()?.to_uppercase();
        Some(format!("{first}{} — {}", letters.as_str(), time.format("%Y-%m-%d %H:%M")))
    };
    dated().unwrap_or_else(|| stem.to_owned())
}

/// When a file was last written.
pub fn written(path: &Path) -> DateTime<Local> {
    path.metadata().and_then(|m| m.modified()).map_or_else(|_| Local::now(), DateTime::from)
}

/// Where a recorded video goes when there is no note to go with it.
pub fn video_place(
    root: &Path,
    video: Option<&Video>,
    style: Style,
    started: DateTime<Local>,
) -> PathBuf {
    let (folder, word) = place(style);
    let untitled = || Video {
        title: format!("{}_{word}", started.format("%Y-%m-%d_%H-%M")),
        author: folder.to_owned(),
    };
    let video = unique(root, video.cloned().unwrap_or_else(untitled));
    root.join(folder_of(&video)).join(format!("{}.mp4", file_name(&video.title)))
}

/// Adds a segment in time order. Hearing a part of the video again replaces the earlier text.
fn insert(segments: &mut Vec<Segment>, new: Segment) {
    segments.retain(|old| {
        let shared = old.end.min(new.end) - old.start.max(new.start);
        shared < 0.6 * (old.end - old.start).max(0.01)
    });
    let at = segments.partition_point(|s| s.start <= new.start);
    segments.insert(at, new);
}

/// Turns a video title into a safe file name.
pub fn file_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c })
        .collect();
    let short: String =
        cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
    let name = short.trim_matches(['.', ' ']);
    let stem = name.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || numbered("COM")
        || numbered("LPT");
    match name {
        "" => "Untitled".to_owned(),
        // Windows refuses these device names. The transcripts folder is ours.
        _ if reserved || name.eq_ignore_ascii_case(TRANSCRIPTS) => format!("_{name}"),
        _ => name.to_owned(),
    }
}

pub struct Transcript {
    pub started: DateTime<Local>,
    pub video: Option<Video>,
    pub style: Style,
    pub segments: Vec<Segment>,
    pub marks: Vec<f64>,
    /// Everyone who was heard, in the order of their first words. Two can have the same name, if one
    /// person was taken for two.
    pub voices: Vec<String>,
    /// For a document, how many pages it has. For a recording 0.
    pub pages: usize,
}

/// Reads a backup file, to continue a video or to rebuild notes.
pub fn read_transcript(path: &Path) -> Result<Transcript> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let started = text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix(HEADER))
        .and_then(|t| NaiveDateTime::parse_from_str(t.trim(), HEADER_TIME).ok())
        .and_then(|t| Local.from_local_datetime(&t).earliest())
        .context("Not a LectureNexus transcript")?;
    let field = |name| text.lines().take(4).find_map(|l| l.strip_prefix(name)).map(str::to_owned);
    let video =
        field(TITLE).map(|title| Video { title, author: field(AUTHOR).unwrap_or_default() });
    let style = field(KIND).and_then(|k| serde_json::from_value(k.into()).ok()).unwrap_or_default();
    let mut segments = Vec::new();
    // A crash can leave the last line incomplete, so unreadable lines are skipped.
    for segment in text.lines().filter_map(parse_segment) {
        insert(&mut segments, segment);
    }
    ensure!(!segments.is_empty(), "The transcript is empty");
    let marks = text.lines().filter_map(|l| l.strip_prefix(MARK)?.parse().ok()).collect();
    let mut voices: Vec<String> = text.lines().filter_map(|l| l.strip_prefix(VOICE)).map(str::to_owned).collect();
    // Older versions only told the microphone from the PC, and did not list them.
    for name in ["Me", "Others"] {
        let speaks = |s: &Segment| s.text.split_once(": ").is_some_and(|(who, _)| who == name);
        if !voices.iter().any(|v| v == name) && segments.iter().any(speaks) {
            voices.push(name.to_owned());
        }
    }
    let pages = text.lines().find_map(|l| l.strip_prefix(PAGES)?.parse().ok()).unwrap_or(0);
    Ok(Transcript { started, video, style, segments, marks, voices, pages })
}

fn parse_segment(line: &str) -> Option<Segment> {
    let (times, text) = line.strip_prefix('[')?.split_once("] ")?;
    let (start, end) = times.split_once(" --> ")?;
    Some(Segment { start: start.parse().ok()?, end: end.parse().ok()?, text: text.to_owned() })
}

/// Gives voices other names in anything that the app wrote about a recording. "Speaker 1" is changed
/// wherever it stands. Any other name can be a word too, so it is only changed before a colon.
pub fn rename_voices(text: &str, names: &[(String, String)]) -> Result<String> {
    let numbered = |name: &str| {
        name.strip_prefix("Speaker ").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let names: Vec<_> = names.iter().filter(|(old, new)| old != new).collect();
    if names.is_empty() {
        return Ok(text.to_owned());
    }
    // In one go, so that two can swap their names.
    let any: Vec<String> = names
        .iter()
        .map(|(old, _)| regex::escape(old) + if numbered(old) { r"\b" } else { r"\*{0,2}:" })
        .collect();
    let any = Regex::new(&format!(r"\b(?:{})", any.join("|")))?;
    let line = |line: &str| {
        if let Some(name) = line.strip_prefix(VOICE) {
            let new = names.iter().find(|(old, _)| old == name).map_or(name, |(_, new)| new);
            return format!("{VOICE}{new}");
        }
        let change = |found: &regex::Captures| {
            let old = found[0].trim_end_matches([':', '*']);
            let new = names.iter().find(|(name, _)| name == old).map_or(old, |(_, new)| new);
            format!("{new}{}", &found[0][old.len()..])
        };
        any.replace_all(line, change).into_owned()
    };
    Ok(text.split('\n').map(line).collect::<Vec<_>>().join("\n"))
}

/// Removes words from the front of `segments` that repeat the end of `tail`.
fn drop_repeated_words(tail: &[&str], segments: &mut Vec<Segment>) {
    const REACH: usize = 12;
    /// The overlap can begin mid-word, which Whisper turns into a word or two of garbage.
    const MAX_GARBAGE: usize = 2;

    let norm = |w: &str| -> String {
        w.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
    };
    // The last word may be cut short: "algo" then "algorithm".
    let same = |a: &str, b: &str| {
        a == b || (a.len().min(b.len()) >= 3 && (a.starts_with(b) || b.starts_with(a)))
    };
    let tail: Vec<String> = tail.iter().map(|w| norm(w)).filter(|w| !w.is_empty()).collect();
    let tail = &tail[tail.len().saturating_sub(REACH)..];
    // Remember where each word sits, because lone punctuation is not compared.
    let head: Vec<(usize, String)> = segments
        .iter()
        .flat_map(|s| s.text.split_whitespace())
        .enumerate()
        .map(|(i, w)| (i, norm(w)))
        .filter(|(_, w)| !w.is_empty())
        .take(REACH + MAX_GARBAGE)
        .collect();

    let repeats = |skip: usize, len: usize| {
        skip + len <= head.len()
            && (0..len).all(|k| same(&tail[tail.len() - len + k], &head[skip + k].1))
    };
    let found = (1..=tail.len()).rev().find_map(|len| {
        let garbage = if len >= 2 { MAX_GARBAGE } else { 0 };
        (0..=garbage).find(|&skip| repeats(skip, len)).map(|skip| skip + len)
    });
    let Some(n) = found else { return };

    let mut to_drop = head[n - 1].0 + 1;
    segments.retain_mut(|s| {
        let words: Vec<&str> = s.text.split_whitespace().collect();
        let here = to_drop.min(words.len());
        if here > 0 {
            s.text = words[here..].join(" ");
            to_drop -= here;
        }
        !s.text.is_empty()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: f64, end: f64, text: &str) -> Segment {
        Segment { start, end, text: text.into() }
    }

    fn dedupe(tail: &str, head: &[&str]) -> String {
        let mut segs: Vec<Segment> = head.iter().map(|t| seg(0.0, 1.0, t)).collect();
        drop_repeated_words(&tail.split_whitespace().collect::<Vec<_>>(), &mut segs);
        segs.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lecturenexus-{name}-{}", std::process::id()))
    }

    #[test]
    fn dated_names_become_titles() {
        assert_eq!(title_of("2026-12-28_09-30_lecture"), "Lecture — 2026-12-28 09:30");
        assert_eq!(title_of("2026-12-28_09-30_meeting (2)"), "Meeting (2) — 2026-12-28 09:30");
        for own in ["Trees", "2026-12-28_09-30", "2026-12-28_09-30_", "ééééééééé notes", ""] {
            assert_eq!(title_of(own), own);
        }
    }

    #[test]
    fn voices_are_written_down_and_renamed() {
        let dir = temp_dir("voices");
        let mut session = Session::open(&dir, None, Style::Meeting, Local::now(), 0.0).unwrap();
        let who = |s: &Segment| Some(["Speaker 1", "Speaker 10"][s.start as usize % 2].to_owned());
        session.append(vec![seg(0.0, 1.0, "Hi."), seg(1.0, 2.0, "Hello."), seg(3.0, 4.0, "So.")], false, false, who).unwrap();
        assert_eq!(session.segments[1].text, "Speaker 10: Hello.");
        assert_eq!(session.segments[2].text, "So.", "the same person goes on");
        let text = std::fs::read_to_string(std::fs::read_dir(dir.join("transcripts/Meetings")).unwrap().next().unwrap().unwrap().path()).unwrap();
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        let named = rename_voices(&text, &[pair("Speaker 1", "Will"), pair("Speaker 10", "Speaker 1")]).unwrap();
        assert!(named.contains("# Voice: Will\n") && named.contains("] Will: Hi.") && named.contains("] Speaker 1: Hello."), "{named}");
        // A name that is a word too.
        let note = "- **Will**: Will you send it?\n- `[00:01]` Will: yes, Will";
        assert_eq!(rename_voices(note, &[pair("Will", "Asha")]).unwrap(), "- **Asha**: Will you send it?\n- `[00:01]` Asha: yes, Will");
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overlap_is_removed() {
        assert_eq!(dedupe("so the tree is balanced", &["is balanced, which means"]), "which means");
        assert_eq!(dedupe("the tree is balanced", &["ee is balanced and fast"]), "and fast");
        assert_eq!(dedupe("we use an algo", &["an algorithm to sort"]), "to sort");
        assert_eq!(dedupe("one two three", &["two", "three four"]), "four");
    }

    #[test]
    fn unrelated_text_is_untouched() {
        assert_eq!(dedupe("one two three", &["completely new words"]), "completely new words");
        assert_eq!(dedupe("", &["hello there"]), "hello there");
        assert_eq!(dedupe("it is a", &["b and a c"]), "b and a c");
    }

    #[test]
    fn untitled_recordings_never_collide_and_survive_a_crash() {
        let dir = temp_dir("untitled");
        let started = Local.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        let mut a = Session::open(&dir, None, Style::Exam, started, 100.0).unwrap();
        let b = Session::open(&dir, None, Style::Exam, started, 100.0).unwrap();
        assert_ne!(a.notes_path, b.notes_path);

        let added = a.append(vec![seg(101.5, 103.25, "arr[0] --> [x] ok")], false, false, |_| None).unwrap();
        assert_eq!(added, [seg(1.5, 3.25, "arr[0] --> [x] ok")], "time counts from the start");
        // What a crash in the middle of a write leaves behind.
        write!(a.backup, "[4.00 --> 5").unwrap();
        let file = dir.join("transcripts/Other lectures/2026-01-02_03-04_transcript.txt");
        let read = read_transcript(&file).unwrap();
        assert_eq!((read.started, read.video, read.segments), (started, None, added));
        drop((a, b));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_video_keeps_one_document_across_recordings() {
        let dir = temp_dir("video");
        let video = Video { title: "Trees: Part 1/2?".into(), author: "CS Channel".into() };
        let day = |d| Local.with_ymd_and_hms(2026, 1, d, 9, 0, 0).unwrap();
        let mut first = Session::open(&dir, Some(video.clone()), Style::Exam, day(1), 0.0).unwrap();
        assert!(first.notes_path.ends_with("CS Channel/Trees Part 1 2.md"));
        first.append(vec![seg(60.0, 70.0, "late part"), seg(70.0, 80.0, "misheard")], false, true, |_| None).unwrap();
        drop(first);

        let mut second = Session::open(&dir, Some(video.clone()), Style::Exam, day(2), 5.0).unwrap();
        assert_eq!(second.started, day(1));
        // Going back to the start, then hearing 70 to 80 again.
        second.append(vec![seg(0.0, 10.0, "intro")], false, true, |_| None).unwrap();
        second.append(vec![seg(70.5, 80.5, "heard well")], false, true, |_| None).unwrap();
        let texts = |s: &[Segment]| s.iter().map(|s| s.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&second.segments), ["intro", "late part", "heard well"]);
        drop(second);
        let read = read_transcript(&dir.join("transcripts/CS Channel/Trees Part 1 2.txt")).unwrap();
        assert_eq!(texts(&read.segments), ["intro", "late part", "heard well"]);
        assert_eq!(read.video, Some(video));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("../../evil"), "evil");
        assert_eq!(file_name("C:\\x|y"), "C x y");
        assert_eq!(file_name("nul.txt"), "_nul.txt");
        assert_eq!(file_name("COM1"), "_COM1");
        assert_eq!(file_name(" ... "), "Untitled");
        assert_eq!(file_name("Transcripts"), "_Transcripts");
        assert_eq!(file_name(&"é".repeat(300)).chars().count(), 100);
    }
}
