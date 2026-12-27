//! Extractive summary: TF-IDF sentence vectors, a cosine similarity graph, and TextRank.

use std::collections::HashMap;

const DAMPING: f32 = 0.85;
const ITERATIONS: usize = 20;
/// Sentences with fewer content words than this rank, but are never picked as notes.
const MIN_CONTENT_WORDS: usize = 4;

/// Picks the best `ratio` of the sentences and returns their indices in lecture order.
/// Each sentence is a list of content-word keys. `boosts` scales its final score.
pub fn summarize(sentences: &[Vec<&str>], boosts: &[f32], ratio: f32) -> Vec<usize> {
    let ranks = text_rank(sentences);
    let mut picked: Vec<usize> =
        (0..sentences.len()).filter(|&i| sentences[i].len() >= MIN_CONTENT_WORDS).collect();
    let score = |i: usize| ranks[i] * boosts[i];
    picked.sort_by(|&a, &b| score(b).total_cmp(&score(a)).then(a.cmp(&b)));
    picked.truncate((sentences.len() as f32 * ratio).ceil() as usize);
    picked.sort_unstable();
    picked
}

fn text_rank(sentences: &[Vec<&str>]) -> Vec<f32> {
    let n = sentences.len();
    let edges = similarity_graph(sentences);
    let weight: Vec<f32> = edges.iter().map(|e| e.iter().map(|(_, w)| w).sum()).collect();
    let mut ranks = vec![1.0; n];
    for _ in 0..ITERATIONS {
        let mut next = vec![1.0 - DAMPING; n];
        for (i, out) in edges.iter().enumerate() {
            for &(j, w) in out {
                next[j] += DAMPING * ranks[i] * w / weight[i];
            }
        }
        ranks = next;
    }
    ranks
}

/// For each sentence, the other sentences that share words with it and their cosine similarity.
fn similarity_graph(sentences: &[Vec<&str>]) -> Vec<Vec<(usize, f32)>> {
    let vectors = tf_idf(sentences);
    let mut postings: HashMap<&str, Vec<(usize, f32)>> = HashMap::new();
    for (i, vector) in vectors.iter().enumerate() {
        for (&term, &w) in vector {
            postings.entry(term).or_default().push((i, w));
        }
    }
    let mut sums = vec![0.0f32; sentences.len()];
    vectors
        .iter()
        .enumerate()
        .map(|(i, vector)| {
            for (term, w) in vector {
                for &(j, other) in &postings[term] {
                    sums[j] += w * other;
                }
            }
            let edges = |(j, s): (usize, &mut f32)| {
                let sim = std::mem::take(s);
                (sim > 0.0 && j != i).then_some((j, sim))
            };
            sums.iter_mut().enumerate().filter_map(edges).collect()
        })
        .collect()
}

/// Unit-length TF-IDF vectors, treating each sentence as a document.
fn tf_idf<'a>(sentences: &[Vec<&'a str>]) -> Vec<HashMap<&'a str, f32>> {
    let mut vectors: Vec<HashMap<&str, f32>> = Vec::with_capacity(sentences.len());
    let mut df: HashMap<&str, f32> = HashMap::new();
    for sentence in sentences {
        let mut tf = HashMap::new();
        for &term in sentence {
            *tf.entry(term).or_insert(0.0) += 1.0;
        }
        for &term in tf.keys() {
            *df.entry(term).or_insert(0.0) += 1.0;
        }
        vectors.push(tf);
    }
    let n = sentences.len() as f32;
    for vector in &mut vectors {
        for (term, w) in vector.iter_mut() {
            *w *= (1.0 + n / df[term]).ln();
        }
        // Summed in a fixed order: HashMap order varies per run and would vary the rounding.
        let mut squares: Vec<f32> = vector.values().map(|w| w * w).collect();
        squares.sort_by(f32::total_cmp);
        let norm = squares.iter().sum::<f32>().sqrt();
        vector.values_mut().for_each(|w| *w /= norm);
    }
    vectors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docs(list: &[&'static str]) -> Vec<Vec<&'static str>> {
        list.iter().map(|s| s.split_whitespace().collect()).collect()
    }

    const LECTURE: [&str; 6] = [
        "hash table store key value",
        "lunch pizza weekend holiday",
        "hash table key lookup constant",
        "hash collision key bucket table",
        "bucket chain collision list",
        "short",
    ];

    #[test]
    fn picks_central_sentences_in_order() {
        let picked = summarize(&docs(&LECTURE), &[1.0; 6], 0.5);
        assert_eq!(picked, [0, 2, 3]);
    }

    #[test]
    fn boost_promotes_a_sentence() {
        let picked = summarize(&docs(&LECTURE), &[1.0, 20.0, 1.0, 1.0, 1.0, 1.0], 0.1);
        assert_eq!(picked, [1]);
    }

    #[test]
    fn handles_empty_and_isolated_input() {
        assert!(summarize(&[], &[], 0.3).is_empty());
        assert_eq!(summarize(&docs(&["one two three four", ""]), &[1.0; 2], 1.0), [0]);
    }
}
