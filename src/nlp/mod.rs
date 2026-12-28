//! Deterministic note engine: transcript segments in, crash notes out. No models, no network.

pub mod cue_detector;
pub mod exporter;
pub mod keywords;
pub mod summarizer;
pub mod text;
pub mod topics;

use crate::config::Config;
use crate::session::Segment;
use anyhow::Result;
use cue_detector::{CueDetector, Cues};
use std::collections::HashSet;
use text::Sentence;

const MAX_TERMS: usize = 20;
/// "Remember this!" is flagged but says nothing.
const MIN_CALLOUT_WORDS: usize = 5;

/// A stretch of the lecture about one subject.
#[derive(Debug, Default)]
pub struct Topic {
    pub start: f64,
    pub title: String,
    pub points: Vec<Sentence>,
}

#[derive(Debug, Default)]
pub struct Notes {
    pub terms: Vec<String>,
    pub callouts: Vec<Sentence>,
    pub topics: Vec<Topic>,
    pub definitions: Vec<Sentence>,
    pub decisions: Vec<Sentence>,
    pub actions: Vec<Sentence>,
    /// Cleaned segments.
    pub transcript: Vec<Segment>,
}

pub struct NoteEngine {
    cues: CueDetector,
    summary_ratio: f32,
}

impl NoteEngine {
    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self { cues: CueDetector::new(&cfg.cues)?, summary_ratio: cfg.summary_ratio })
    }

    /// Cleans freshly transcribed segments and flags each sentence, for the live view.
    pub fn live(&self, segments: &[Segment]) -> Vec<(Sentence, Cues)> {
        let mark = |s: Sentence| {
            let cues = self.cues.detect(&s.text);
            (s, cues)
        };
        text::sentences(&clean_all(segments)).into_iter().map(mark).collect()
    }

    pub fn build(&self, segments: &[Segment]) -> Notes {
        let transcript = clean_all(segments);
        let sentences = text::sentences(&transcript);
        let hinglish = text::is_hinglish(sentences.iter().map(|s| s.text.as_str()));
        let tokens: Vec<_> = sentences.iter().map(|s| text::tokens(text::without_speaker(&s.text), hinglish)).collect();
        let cues: Vec<_> = sentences.iter().map(|s| self.cues.detect(&s.text)).collect();
        let terms = keywords::extract(&tokens, MAX_TERMS);

        let term_keys: HashSet<&str> =
            terms.iter().flat_map(|t| &t.keys).map(String::as_str).collect();
        let content: Vec<Vec<&str>> = tokens
            .iter()
            .map(|t| t.iter().filter(|t| !t.is_stopword).map(|t| t.key.as_str()).collect())
            .collect();
        let boosts: Vec<f32> = content
            .iter()
            .zip(&cues)
            .map(|(words, cue)| {
                let hits = words.iter().filter(|w| term_keys.contains(*w)).count().min(5);
                cue.boost() * (1.0 + 0.08 * hits as f32)
            })
            .collect();

        let points = summarizer::summarize(&content, &boosts, self.summary_ratio);
        let starts = topics::starts(&content);
        let topics = starts
            .iter()
            .enumerate()
            .map(|(n, &from)| {
                let to = starts.get(n + 1).copied().unwrap_or(sentences.len());
                let title: Vec<String> =
                    keywords::extract(&tokens[from..to], 2).into_iter().map(|t| t.text).collect();
                Topic {
                    start: sentences.get(from).map_or(0.0, |s| s.start),
                    title: title.join(", "),
                    points: points
                        .iter()
                        .filter(|p| (from..to).contains(p))
                        .map(|&i| sentences[i].clone())
                        .collect(),
                }
            })
            .filter(|t| !t.points.is_empty())
            .collect();

        let select = |keep: &dyn Fn(usize) -> bool| -> Vec<Sentence> {
            (0..sentences.len()).filter(|&i| keep(i)).map(|i| sentences[i].clone()).collect()
        };
        let long_enough = |i: usize| tokens[i].len() >= MIN_CALLOUT_WORDS;
        Notes {
            terms: terms.into_iter().map(|t| t.text).collect(),
            callouts: select(&|i| cues[i].is_callout() && long_enough(i)),
            definitions: select(&|i| (cues[i].definition || cues[i].formula) && long_enough(i)),
            decisions: select(&|i| cues[i].decision && long_enough(i)),
            actions: select(&|i| cues[i].action && long_enough(i)),
            topics,
            transcript,
        }
    }
}

impl Notes {
    /// Says who is speaking also where a line was picked from the middle of what they said.
    pub fn with_speakers(mut self, voices: &[String]) -> Self {
        let speaker = |text: &str| Some(text.split_once(": ")?.0).filter(|who| voices.iter().any(|v| v == who)).map(str::to_owned);
        let begins: Vec<(f64, String)> =
            self.transcript.iter().filter_map(|s| Some((s.start, speaker(&s.text)?))).collect();
        let points = self.topics.iter_mut().flat_map(|t| &mut t.points);
        for s in points.chain(&mut self.decisions).chain(&mut self.actions) {
            let before = begins.partition_point(|(start, _)| *start <= s.start + 0.01);
            if let (None, Some((_, who))) = (speaker(&s.text), before.checked_sub(1).map(|n| &begins[n])) {
                s.text = format!("{who}: {}", s.text);
            }
        }
        self
    }
}

fn clean_all(segments: &[Segment]) -> Vec<Segment> {
    segments
        .iter()
        .map(|s| Segment { text: text::clean(&s.text), ..*s })
        .filter(|s| !s.text.is_empty())
        .collect()
}
