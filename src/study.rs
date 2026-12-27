//! Exam notes: a language model reads the transcript, and this turns its answer into a document.

use crate::connect::writer::Writer;
use crate::nlp::exporter::{self, one_line, timestamp};
use crate::session::Segment;
use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::fmt::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Words the model reads at a time. More makes it skip things.
const PART_WORDS: usize = 1800;
/// Too little to study from.
pub const MIN_WORDS: usize = 40;
/// Parts that are worked on at the same time.
const WORKERS: usize = 3;
/// Starts the line that tells which model wrote the notes.
pub const MARK: &str = "- **Exam notes:** ";

const TASK: &str = r#"You turn a lecture transcript into crash notes that a student revises from the night before an exam.

The transcript comes from speech recognition. It may be English, Hindi in Roman letters, or a mix, and technical terms are often misheard. Work out the term that was meant from the context and write it correctly.

Rules:
- Write simple, correct English, whatever language the teacher speaks.
- Use only what the lecture teaches. Never add facts, numbers or examples that are not in it.
- Leave out greetings, sponsors, requests to subscribe, and small talk.
- Every point is one short, complete sentence that makes sense without the lecture. Say the fact itself, not that the lecture mentions it.
- Put `backticks` around code and formulas, and **bold** around the one term that matters in a point.
- "start" is the number in square brackets of the transcript line where it is said.
- Use an empty list where the lecture offers nothing. Do not pad.

Reply with one JSON object and nothing else:
{
 "overview": ["the 3 to 6 facts to remember if there is time for nothing else"],
 "terms": ["key terms, correctly spelled"],
 "important": [{"start": 0, "text": "what the teacher stresses, or what exams and interviews ask"}],
 "topics": [{"start": 0, "title": "short title", "points": ["2 to 7 points in teaching order"]}],
 "definitions": [{"start": 0, "term": "term or formula name", "meaning": "definition or formula in one sentence"}],
 "questions": [{"question": "a likely exam question", "answer": "a model answer in 1 to 3 sentences"}]
}"#;

const MERGE: &str = r#"These are the most important facts from each part of one lecture, in order. Choose and combine them into the 5 to 8 facts to remember for an exam if there is time for nothing else. Add nothing new. Reply with one JSON object and nothing else: {"overview": ["fact"]}"#;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Guide {
    overview: Vec<String>,
    terms: Vec<String>,
    important: Vec<Important>,
    topics: Vec<Topic>,
    definitions: Vec<Definition>,
    questions: Vec<Question>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Important {
    #[serde(deserialize_with = "seconds")]
    start: f64,
    text: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Topic {
    #[serde(deserialize_with = "seconds")]
    start: f64,
    title: String,
    points: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Definition {
    #[serde(deserialize_with = "seconds")]
    start: f64,
    term: String,
    meaning: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Question {
    question: String,
    answer: String,
}

/// Accepts 75, "75", "[75]" and "1:15".
fn seconds<'de, D: Deserializer<'de>>(from: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(from)?;
    let text = value.as_str().unwrap_or_default().trim_matches(['[', ']', ' ']);
    let spoken = || text.split(':').try_fold(0.0, |t, p| Some(t * 60.0 + p.parse::<f64>().ok()?));
    Ok(value.as_f64().or_else(spoken).unwrap_or(0.0))
}

/// Writes exam notes from a transcript. Returns them with the name of the model.
pub fn make(writer: &Writer, transcript: &[Segment]) -> Result<(Guide, String)> {
    let parts = split(transcript);
    let words: usize = transcript.iter().map(|s| s.text.split_whitespace().count()).sum();
    ensure!(words >= MIN_WORDS, "There is too little speech in this lecture for exam notes");

    let next = AtomicUsize::new(0);
    let done: Vec<OnceLock<(Guide, String)>> = parts.iter().map(|_| OnceLock::new()).collect();
    let failed = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(parts.len()) {
            scope.spawn(|| {
                while failed.lock().unwrap().is_none() {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(part) = parts.get(n) else { return };
                    let made = writer
                        .ask(TASK, part, 8000)
                        .and_then(|(json, model)| Ok((serde_json::from_value(json)?, model)));
                    match made {
                        Ok(guide) => drop(done[n].set(guide)),
                        Err(e) => *failed.lock().unwrap() = Some(e),
                    }
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }

    let mut whole = Guide::default();
    let mut model = String::new();
    for (guide, by) in done.into_iter().filter_map(OnceLock::into_inner) {
        whole.overview.extend(guide.overview);
        whole.terms.extend(guide.terms);
        whole.important.extend(guide.important);
        whole.topics.extend(guide.topics);
        whole.definitions.extend(guide.definitions);
        whole.questions.extend(guide.questions);
        model = by;
    }
    if parts.len() > 1 {
        // Without this step the list is long, but still right.
        match writer.ask(MERGE, &whole.overview.join("\n"), 3000) {
            Ok((json, _)) => {
                let merged: Guide = serde_json::from_value(json).unwrap_or_default();
                if !merged.overview.is_empty() {
                    whole.overview = merged.overview;
                }
            }
            Err(e) => tracing::warn!("Cannot shorten the overview: {e:#}"),
        }
    }
    whole.tidy(transcript.iter().fold(0.0, |end, s| s.end.max(end)));
    ensure!(!whole.topics.is_empty(), "The model found nothing to learn in this lecture");
    Ok((whole, model))
}

/// Numbered transcript lines, in parts the model can read with care.
fn split(transcript: &[Segment]) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut words = 0;
    for s in transcript {
        let count = s.text.split_whitespace().count();
        if words > 0 && words + count > PART_WORDS {
            parts.push(String::new());
            words = 0;
        }
        words += count;
        let _ = writeln!(parts.last_mut().unwrap(), "[{:.0}] {}", s.start, s.text);
    }
    parts
}

impl Guide {
    /// Drops empty and repeated entries, and times that are not in the lecture.
    fn tidy(&mut self, end: f64) {
        let fix = |start: &mut f64| *start = start.clamp(0.0, end);
        let mut seen = std::collections::HashSet::new();
        let mut new = |kind: &str, text: &str| {
            !text.trim().is_empty() && seen.insert(format!("{kind}{}", text.trim().to_lowercase()))
        };
        self.overview.retain(|t| new("o", t));
        self.terms.retain(|t| new("t", &t.replace('`', "")));
        self.important.retain(|i| new("i", &i.text));
        self.definitions.retain(|d| !d.meaning.trim().is_empty() && new("d", &d.term));
        self.questions.retain(|q| !q.answer.trim().is_empty() && new("q", &q.question));
        for topic in &mut self.topics {
            topic.points.retain(|p| !p.trim().is_empty());
        }
        self.topics.retain(|t| !t.points.is_empty());
        self.important.iter_mut().for_each(|i| fix(&mut i.start));
        self.topics.iter_mut().for_each(|t| fix(&mut t.start));
        self.definitions.iter_mut().for_each(|d| fix(&mut d.start));
        self.important.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.topics.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
}

pub fn render(header: &exporter::Header, model: &str, guide: &Guide, transcript: &[Segment]) -> String {
    let mut md = exporter::head(header);
    let _ = writeln!(md, "{MARK}{model}");
    if !guide.overview.is_empty() {
        md.push_str("\n## 🎯 Quick Revision\n");
        for fact in &guide.overview {
            let _ = writeln!(md, "- {}", one_line(fact));
        }
    }
    if !guide.terms.is_empty() {
        let terms: Vec<_> =
            guide.terms.iter().map(|t| format!("`{}`", one_line(&t.replace('`', "")))).collect();
        let _ = writeln!(md, "\n## 🔑 Key Concepts & Terms\n- {}", terms.join(", "));
    }
    if !guide.important.is_empty() {
        md.push_str("\n## ⚡ High-Priority Interview & Exam Callouts\n");
        for i in &guide.important {
            let _ = writeln!(md, "- `[{}]` {}", timestamp(i.start), one_line(&i.text));
        }
    }
    md.push_str("\n## 📝 Crash Notes\n");
    for (n, topic) in guide.topics.iter().enumerate() {
        let gap = if n > 0 { "\n" } else { "" };
        let _ = writeln!(md, "{gap}### [{}] {}", timestamp(topic.start), one_line(&topic.title));
        for point in &topic.points {
            let _ = writeln!(md, "- {}", one_line(point));
        }
    }
    if !guide.definitions.is_empty() {
        md.push_str("\n## 📖 Definitions & Formulas\n");
        for d in &guide.definitions {
            let term = one_line(&d.term.replace("**", ""));
            let _ =
                writeln!(md, "- `[{}]` **{term}**: {}", timestamp(d.start), one_line(&d.meaning));
        }
    }
    if !guide.questions.is_empty() {
        md.push_str("\n## ❓ Likely Exam Questions\n");
        for q in &guide.questions {
            let question = one_line(&q.question.replace("**", ""));
            let _ = writeln!(md, "- **{question}**\n  - {}", one_line(&q.answer));
        }
    }
    exporter::transcript(&mut md, transcript);
    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn seg(start: f64, text: &str) -> Segment {
        Segment { start, end: start + 5.0, text: text.into() }
    }

    #[test]
    fn long_lectures_are_split_without_losing_a_line() {
        let lecture: Vec<_> = (0..500).map(|i| seg(i as f64 * 5.0, &"word ".repeat(12))).collect();
        let parts = split(&lecture);
        assert_eq!(parts.len(), 4);
        assert_eq!(parts.iter().map(|p| p.lines().count()).sum::<usize>(), 500);
        assert!(parts[1].starts_with("[750] word"));
    }

    #[test]
    fn a_sloppy_answer_becomes_a_clean_document() {
        let mut guide: Guide = serde_json::from_str(
            r#"{"overview": ["Heaps are trees.", "heaps are trees.", ""], "terms": ["`heap`"],
                "important": [{"start": "1:05", "text": "Root is\nthe max"}, {"start": 9999, "text": "Late"}],
                "topics": [{"start": "[30]", "title": "Heap <b>", "points": ["A **heap** is a tree."]}, {"title": "Empty"}],
                "definitions": [{"start": 40, "term": "Heap", "meaning": "a tree"}, {"term": "x"}],
                "questions": [{"question": "What is a heap?", "answer": "A tree."}], "extra": 1}"#,
        )
        .unwrap();
        guide.tidy(100.0);
        let header = exporter::Header {
            video: None,
            started: chrono::Local.with_ymd_and_hms(2026, 1, 2, 3, 4, 0).unwrap(),
            duration: 100.0,
            model: "m",
            skipped: 0.0,
        };
        let md = render(&header, "big-model, NVIDIA", &guide, &[seg(0.0, "hello")]);
        assert!(md.contains("\n- **Exam notes:** big-model, NVIDIA\n"), "{md}");
        assert!(md.contains("Quick Revision\n- Heaps are trees.\n\n"), "{md}");
        assert!(md.contains("- `[01:05]` Root is the max\n- `[01:40]` Late\n"), "{md}");
        assert!(md.contains("### [00:30] Heap &lt;b>\n- A **heap** is a tree.\n"), "{md}");
        assert!(!md.contains("Empty") && !md.contains("**x**"), "{md}");
        assert!(md.contains("- **What is a heap?**\n  - A tree.\n"), "{md}");
        assert!(md.contains("- `[00:00]` hello\n"), "{md}");
    }
}
