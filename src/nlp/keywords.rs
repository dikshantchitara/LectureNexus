use super::text::Token;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Candidate<'a> {
    count: usize,
    sentences: HashSet<usize>,
    surfaces: HashMap<String, usize>,
    /// Strongest sign seen that this is a technical term.
    weight: f32,
    parts: Vec<&'a str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    pub text: String,
    /// The `Token::key`s it is made of.
    pub keys: Vec<String>,
}

/// Ranks one- and two-word terms by TF-IDF, favouring acronyms and capitalised names.
pub fn extract(sentences: &[Vec<Token>], limit: usize) -> Vec<Term> {
    let mut found: HashMap<String, Candidate> = HashMap::new();
    for (i, tokens) in sentences.iter().enumerate() {
        for (at, token) in tokens.iter().enumerate() {
            if token.is_stopword {
                continue;
            }
            let weight = technical_weight(token.surface, at == 0);
            add(&mut found, i, token.surface.to_owned(), weight, vec![&token.key]);
            let Some(next) = tokens.get(at + 1) else { continue };
            if next.is_stopword || !next.follows_previous || token.key == next.key {
                continue;
            }
            // The weaker word decides, or "B-Tree cost" would pass as a term.
            let pair = weight.min(technical_weight(next.surface, false));
            let surface = format!("{} {}", token.surface, next.surface);
            add(&mut found, i, surface, pair * 1.6, vec![&token.key, &next.key]);
        }
    }
    found.retain(|_, c| match c.parts.len() {
        1 => c.count >= 2 || c.weight >= 2.0,
        // Once is enough only when both words look like part of a name.
        _ => c.count >= 2 || c.weight >= 1.6 * 1.5,
    });

    // Drop "cap" when it mostly appears inside "CAP theorem".
    let mut covered: HashMap<&str, usize> = HashMap::new();
    for c in found.values().filter(|c| c.parts.len() == 2) {
        for part in &c.parts {
            let best = covered.entry(part).or_default();
            *best = c.count.max(*best);
        }
    }

    let total = sentences.len() as f32;
    let mut ranked: Vec<(f32, &String, &Candidate)> = found
        .iter()
        .filter(|(key, c)| {
            c.parts.len() == 2 || covered.get(key.as_str()).is_none_or(|&n| n * 2 < c.count)
        })
        .map(|(key, c)| {
            let idf = (1.0 + total / c.sentences.len() as f32).ln();
            (c.count as f32 * idf * c.weight, key, c)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, c)| Term {
            text: c.surfaces.iter().max_by_key(|(s, n)| (**n, Reverse(*s))).unwrap().0.clone(),
            keys: c.parts.iter().map(|p| p.to_string()).collect(),
        })
        .collect()
}

fn add<'a>(
    found: &mut HashMap<String, Candidate<'a>>,
    sentence: usize,
    surface: String,
    weight: f32,
    parts: Vec<&'a str>,
) {
    let c = found.entry(parts.join(" ")).or_default();
    c.count += 1;
    c.sentences.insert(sentence);
    *c.surfaces.entry(surface).or_default() += 1;
    c.weight = c.weight.max(weight);
    c.parts = parts;
}

fn technical_weight(surface: &str, starts_sentence: bool) -> f32 {
    let capitals = surface.chars().filter(|c| c.is_uppercase()).count();
    if surface.contains(['(', '+', '#']) || surface.chars().any(char::is_numeric) || capitals >= 2 {
        2.5
    } else if capitals == 1 && !starts_sentence {
        1.5
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nlp::text::tokens;

    #[test]
    fn finds_acronyms_names_and_repeated_phrases() {
        let lecture = [
            "The CAP Theorem limits every distributed database.",
            "A distributed database must handle a partition.",
            "Queues are different, because a queue is ordered.",
            "Lookups in a B-Tree cost O(log n) here.",
            "We had lunch and it was sunny.",
        ];
        let sentences: Vec<_> = lecture.iter().map(|s| tokens(s, false)).collect();
        let terms: Vec<String> = extract(&sentences, 20).into_iter().map(|t| t.text).collect();
        for expected in ["CAP Theorem", "distributed database", "B-Tree", "O(log n)"] {
            assert!(terms.iter().any(|t| t == expected), "{expected} missing from {terms:?}");
        }
        assert!(terms.iter().any(|t| t.eq_ignore_ascii_case("queue") || t == "Queues"));
        for noise in ["lunch", "sunny", "CAP", "database"] {
            assert!(!terms.iter().any(|t| t == noise), "{noise} should not be in {terms:?}");
        }
    }
}
