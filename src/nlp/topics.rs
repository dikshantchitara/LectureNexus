//! Splits a lecture where its vocabulary shifts (TextTiling).

use std::collections::HashMap;

/// Sentences compared on each side of a possible boundary.
const WINDOW: usize = 8;
const MIN_SENTENCES: usize = 10;

/// Returns the index of the first sentence of each topic. The first one is always 0.
pub fn starts(sentences: &[Vec<&str>]) -> Vec<usize> {
    let n = sentences.len();
    let mut starts = vec![0];
    if n < 2 * MIN_SENTENCES {
        return starts;
    }
    // similarity[i] compares the text before and after sentence i.
    let similarity: Vec<f32> = (0..n)
        .map(|i| cosine(&sentences[i.saturating_sub(WINDOW)..i], &sentences[i..(i + WINDOW).min(n)]))
        .collect();
    // How deep each dip is, measured from the nearest peak on both sides.
    let depth = |i: usize| {
        let climb = |range: &mut dyn Iterator<Item = usize>| {
            let mut peak = similarity[i];
            for j in range {
                if similarity[j] < peak {
                    break;
                }
                peak = similarity[j];
            }
            peak - similarity[i]
        };
        climb(&mut (1..i).rev()) + climb(&mut (i + 1..n))
    };
    let depths: Vec<f32> = (0..n).map(|i| if i == 0 { 0.0 } else { depth(i) }).collect();
    let mean = depths.iter().sum::<f32>() / n as f32;
    let spread = (depths.iter().map(|d| (d - mean).powi(2)).sum::<f32>() / n as f32).sqrt();

    let mut candidates: Vec<usize> = (MIN_SENTENCES..=n - MIN_SENTENCES)
        .filter(|&i| depths[i] > (mean + spread).max(0.1))
        .collect();
    candidates.sort_by(|&a, &b| depths[b].total_cmp(&depths[a]).then(a.cmp(&b)));
    for c in candidates {
        if starts.iter().all(|s| s.abs_diff(c) >= MIN_SENTENCES) {
            starts.push(c);
        }
    }
    starts.sort_unstable();
    starts
}

fn cosine(a: &[Vec<&str>], b: &[Vec<&str>]) -> f32 {
    let count = |side: &[Vec<&str>]| {
        let mut m: HashMap<String, f32> = HashMap::new();
        side.iter().flatten().for_each(|w| *m.entry(w.to_string()).or_default() += 1.0);
        m
    };
    let (a, b) = (count(a), count(b));
    let dot: f32 = a.iter().filter_map(|(w, x)| b.get(w).map(|y| x * y)).sum();
    let norm = |m: &HashMap<String, f32>| m.values().map(|x| x * x).sum::<f32>().sqrt();
    let scale = norm(&a) * norm(&b);
    if scale == 0.0 { 0.0 } else { dot / scale }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_where_the_subject_changes() {
        let (a, b) = (["heap", "tree", "node", "root"], ["packet", "router", "socket", "port"]);
        let lecture: Vec<Vec<&str>> = (0..40)
            .map(|i| {
                let words = if i < 22 { a } else { b };
                vec![words[i % 4], words[(i + 1) % 4], words[(i * 3) % 4]]
            })
            .collect();
        let found = starts(&lecture);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[1].abs_diff(22) <= 1, "{found:?}");
        assert_eq!(starts(&lecture[..15]), [0]);
        assert_eq!(starts(&lecture[..21]), [0], "one subject stays whole");
    }
}
