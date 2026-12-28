use super::Notes;
use super::text::Sentence;
use crate::config::Style;
use crate::media::Video;
use crate::session::Segment;
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use regex::Regex;
use std::fmt::Write;
use std::path::Path;
use std::sync::LazyLock;

pub struct Header<'a> {
    pub video: Option<&'a Video>,
    pub style: Style,
    pub started: DateTime<Local>,
    pub duration: f64,
    /// The speech model, or empty if that is not known any more.
    pub model: &'a str,
    /// Seconds of audio that could not be transcribed.
    pub skipped: f64,
    /// Moments that the user marked, in seconds.
    pub marks: &'a [f64],
    /// For a document, how many pages it has. For a recording 0.
    pub pages: usize,
}

/// The title and the facts about the recording.
pub fn head(header: &Header) -> String {
    let mut md = String::new();
    let secs = header.duration.round() as u64;
    let _ = write!(md, "# {}\n- ", header.title());
    let _ = match header.pages {
        0 => write!(md, "**Duration:** {}m {:02}s", secs / 60, secs % 60),
        1 => write!(md, "**Length:** 1 page"),
        n => write!(md, "**Length:** {n} pages"),
    };
    if !header.model.is_empty() {
        let _ = write!(md, " | **Model:** {}", header.model);
    }
    md.push('\n');
    if let Some(video) = header.video {
        let _ = writeln!(md, "- **{}:** {}", if header.pages > 0 { "Added" } else { "Recorded" }, header.started.format("%Y-%m-%d %H:%M"));
        if !video.author.is_empty() {
            let _ = writeln!(md, "- **From:** {}", one_line(&video.author));
        }
    }
    if header.skipped >= 1.0 {
        let _ = writeln!(md, "- **Audio not transcribed:** {:.0}s (see the log)", header.skipped);
    }
    md
}

pub fn render(header: &Header, notes: &Notes) -> String {
    let mut md = head(header);
    marks(&mut md, header.marks, &notes.transcript);
    let meeting = header.style == Style::Meeting;
    if meeting {
        section(&mut md, "✅ Decisions", &notes.decisions);
        md.push_str("\n## 📌 Action Items\n");
        if notes.actions.is_empty() {
            md.push_str("_None found._\n");
        }
        for s in &notes.actions {
            task(&mut md, s.start, &one_line(&s.text));
        }
    }
    md.push_str("\n## 🔑 Key Concepts & Terms\n");
    if notes.terms.is_empty() {
        md.push_str("_None found._\n");
    } else {
        let terms: Vec<_> = notes.terms.iter().map(|t| format!("`{t}`")).collect();
        let _ = writeln!(md, "- {}", terms.join(", "));
    }
    if header.style == Style::Exam {
        section(&mut md, "⚡ High-Priority Interview & Exam Callouts", &notes.callouts);
    }
    let _ = writeln!(md, "\n## {}", if meeting { "📝 Discussion" } else { "📝 Chronological Crash Notes" });
    if notes.topics.is_empty() {
        md.push_str("_None found._\n");
    }
    for (i, topic) in notes.topics.iter().enumerate() {
        // A heading over a single topic would only repeat the title.
        if notes.topics.len() > 1 {
            let gap = if i > 0 { "\n" } else { "" };
            let title = topic.title.replace('<', "&lt;");
            let _ = writeln!(md, "{gap}### [{}] {title}", timestamp(topic.start));
        }
        for s in &topic.points {
            bullet(&mut md, s.start, &s.text);
        }
    }
    if !meeting {
        section(&mut md, "📖 Definitions & Formulas", &notes.definitions);
    }
    transcript(&mut md, &notes.transcript);
    md
}

/// What was said when the user marked a moment. The mark comes a little after the words.
pub fn marks(md: &mut String, marks: &[f64], transcript: &[Segment]) {
    const BEFORE: f64 = 8.0;
    let mut said: Vec<&[Segment]> = marks
        .iter()
        .map(|mark| {
            let from = transcript.partition_point(|s| s.end <= mark - BEFORE);
            let to = transcript.partition_point(|s| s.start <= *mark);
            // After a silence, the last words before it.
            &transcript[from.min(to.saturating_sub(1))..to]
        })
        .filter(|said| !said.is_empty())
        .collect();
    said.sort_by(|a, b| a[0].start.total_cmp(&b[0].start));
    said.dedup_by_key(|s| s[0].start as u64);
    if !said.is_empty() {
        md.push_str("\n## ⭐ Marked Moments\n");
    }
    for part in said {
        let text: Vec<_> = part.iter().map(|s| s.text.as_str()).collect();
        bullet(md, part[0].start, &text.join(" "));
    }
}

pub fn transcript(md: &mut String, segments: &[Segment]) {
    md.push_str("\n<details>\n<summary>Full Timestamped Transcript</summary>\n\n");
    for s in segments {
        bullet(md, s.start, &s.text);
    }
    md.push_str("\n</details>\n");
}

impl Header<'_> {
    pub fn title(&self) -> String {
        let kind = match self.style {
            Style::Exam => "Lecture Crash Notes",
            Style::Meeting => "Meeting",
            Style::Summary => "Recording",
        };
        match self.video {
            Some(v) => one_line(&v.title),
            None => format!("{kind} — {}", self.started.format("%Y-%m-%d %H:%M")),
        }
    }
}

/// Puts page numbers in the place of the times in a finished note. Page 3 is minute 3.
pub fn number_pages(markdown: &str) -> String {
    static TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^(### |- (?:\[ \] )?`)\[(?:(\d+):)?(\d\d):\d\d\]").unwrap());
    let page = |time: &regex::Captures| {
        let number = |n: usize| time.get(n).and_then(|m| m.as_str().parse::<usize>().ok()).unwrap_or(0);
        format!("{}[p. {}]", &time[1], number(2) * 60 + number(3))
    };
    TIME.replace_all(markdown, page).replace("<summary>Full Timestamped Transcript</summary>", "<summary>Text of the document</summary>")
}

/// For text from outside: it must not break the line or start an HTML tag.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").replace('<', "&lt;")
}

/// Replaces the file in one step, so a crash mid-save cannot destroy earlier notes.
pub fn save(path: &Path, markdown: &str) -> Result<()> {
    // The whole name, because a transcript and its note differ only in their endings.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, markdown)
        .and_then(|()| std::fs::rename(&tmp, path))
        .with_context(|| format!("Cannot write {}", path.display()))
}

fn section(md: &mut String, title: &str, sentences: &[Sentence]) {
    let _ = writeln!(md, "\n## {title}");
    if sentences.is_empty() {
        md.push_str("_None found._\n");
    }
    for s in sentences {
        bullet(md, s.start, &s.text);
    }
}

fn bullet(md: &mut String, start: f64, text: &str) {
    // "vector<int>" would otherwise vanish as an unknown HTML tag.
    let _ = writeln!(md, "- `[{}]` {}", timestamp(start), text.replace('<', "&lt;"));
}

/// A line with a box to tick. `text` must be safe already.
pub fn task(md: &mut String, start: f64, text: &str) {
    let _ = writeln!(md, "- [ ] `[{}]` {text}", timestamp(start));
}

/// `MM:SS`, or `H:MM:SS` from one hour on, like video players show it.
pub fn timestamp(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::nlp::NoteEngine;
    use chrono::TimeZone;

    const LECTURE: &str = "\
Welcome back everybody, today we are going to talk about hash tables.
A hash table is defined as a data structure that maps keys to values using a hash function.
[MUSIC]
The hash function converts the key into an index of the bucket array.
I had some coffee this morning and it was really good.
When two keys land in the same bucket, we call that a hash collision.
Collisions are handled with separate chaining, where each bucket stores a linked list.
This is important, interviewers love to ask how a hash table handles a hash collision.
The average time complexity of a lookup in a hash table is O(1), but the worst case is O(n).
The load factor equals the number of keys divided by the number of buckets.
Okay so let me just move this window over here.
In Java the HashMap class resizes the bucket array when the load factor passes 0.75.
Remember this!
Thank you.";

    #[test]
    fn a_mark_shows_what_was_said_just_before() {
        let said = |start: f64, text: &str| Segment { start, end: start + 5.0, text: text.into() };
        let transcript = [said(0.0, "one"), said(5.0, "two"), said(10.0, "three"), said(60.0, "four")];
        let mut md = String::new();
        // Twice the same moment, one in the silence, and one before anything was said.
        marks(&mut md, &[40.0, 14.0, 14.5, 0.0], &transcript[..]);
        assert_eq!(md, "\n## ⭐ Marked Moments\n- `[00:00]` one\n- `[00:05]` two three\n- `[00:10]` three\n");
        let mut md = String::new();
        marks(&mut md, &[], &transcript);
        marks(&mut md, &[3.0], &[]);
        assert!(md.is_empty(), "{md}");
    }

    #[test]
    fn lecture_becomes_structured_notes() {
        let segments: Vec<Segment> = LECTURE
            .lines()
            .enumerate()
            .map(|(i, l)| Segment { start: i as f64 * 6.0, end: i as f64 * 6.0 + 6.0, text: l.into() })
            .collect();
        let engine = NoteEngine::new(&Config::parse("").unwrap()).unwrap();
        let notes = engine.build(&segments);
        let header = Header {
            video: None,
            style: Style::Exam,
            started: Local.with_ymd_and_hms(2026, 1, 2, 3, 4, 0).unwrap(),
            duration: 84.0,
            model: "ggml-base.en-q5_1",
            skipped: 0.0,
            marks: &[],
            pages: 0,
        };
        let md = render(&header, &notes);
        println!("{md}");

        assert!(md.starts_with(
            "# Lecture Crash Notes — 2026-01-02 03:04\n- **Duration:** 1m 24s | **Model:** ggml-base.en-q5_1\n"
        ));
        let has = |list: &[Sentence], part: &str| list.iter().any(|s| s.text.contains(part));
        assert!(notes.terms.iter().any(|t| t.eq_ignore_ascii_case("hash table")), "{:?}", notes.terms);
        assert!(has(&notes.callouts, "interviewers love"));
        assert!(has(&notes.callouts, "O(1)"));
        assert!(!has(&notes.callouts, "Remember this!"));
        assert!(has(&notes.definitions, "is defined as"));
        assert!(has(&notes.definitions, "load factor equals"));
        assert_eq!(notes.topics.len(), 1, "too short to split");
        let points = &notes.topics[0].points;
        assert_eq!(points.len(), 4);
        assert!(points.is_sorted_by(|a, b| a.start < b.start));
        for noise in ["coffee", "window", "Welcome"] {
            assert!(!has(points, noise), "{noise} in {points:?}");
        }
        assert!(!md.contains("MUSIC"));
        assert_eq!(md, render(&header, &engine.build(&segments)), "output must be deterministic");

        let video = Video { title: "Hash <b>Tables</b>\n# x".into(), author: "CS Channel".into() };
        let md = render(&Header { video: Some(&video), ..header }, &notes);
        assert!(md.starts_with("# Hash &lt;b>Tables&lt;/b> # x\n"), "{md}");
        assert!(md.contains("- **From:** CS Channel\n"));
    }

    #[test]
    fn meetings_get_tasks_without_any_model() {
        let said = ["We have decided to launch in June.", "Priya, can you send the budget by Friday?"];
        let segments: Vec<Segment> = (0..)
            .zip(said)
            .map(|(i, l)| Segment { start: i as f64 * 6.0, end: i as f64 * 6.0 + 6.0, text: l.into() })
            .collect();
        let header = Header {
            video: None,
            style: Style::Meeting,
            started: Local.with_ymd_and_hms(2026, 1, 2, 3, 4, 0).unwrap(),
            duration: 12.0,
            model: "m",
            skipped: 0.0,
            marks: &[],
            pages: 0,
        };
        let md = render(&header, &NoteEngine::new(&Config::parse("").unwrap()).unwrap().build(&segments));
        assert!(md.starts_with("# Meeting — 2026-01-02 03:04\n"), "{md}");
        assert!(md.contains("Decisions\n- `[00:00]` We have decided to launch in June.\n"), "{md}");
        assert!(md.contains("- [ ] `[00:06]` Priya, can you send the budget by Friday?\n"), "{md}");
        assert!(!md.contains("Exam"), "{md}");
    }

    #[test]
    fn empty_transcript_and_long_timestamps() {
        let engine = NoteEngine::new(&Config::parse("").unwrap()).unwrap();
        assert!(engine.build(&[]).topics.is_empty());
        assert_eq!(timestamp(252.9), "04:12");
        assert_eq!(timestamp(3725.0), "1:02:05");
    }
}
