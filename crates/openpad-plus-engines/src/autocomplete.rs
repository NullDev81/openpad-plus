use std::collections::HashMap;

const MAX_VOCAB_SIZE: usize = 20_000;
const MAX_NGRAM_FOLLOWERS: usize = 128;
const MAX_INDEX_BYTES: usize = 512 * 1024;
const MAX_WORD_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, Default)]
struct WordStats {
    count: u32,
    last_seen: u64,
}

/// Deterministic, `std`-only predictive autocomplete engine combining:
/// - Live buffer word/identifier frequency index
/// - Bigram and trigram next-word statistics with recency boost
/// - Case-insensitive subsequence fuzzy scoring with camelCase/snake_case boundary bonuses
#[derive(Debug, Default)]
pub struct AutocompleteEngine {
    vocab: HashMap<String, WordStats>,
    bigrams: HashMap<String, HashMap<String, u32>>,
    trigrams: HashMap<(String, String), HashMap<String, u32>>,
    tick: u64,
    last_indexed_version: Option<u64>,
}

impl AutocompleteEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Re-indexes `text` only if `doc_version` changed, bounding scan window to keep
    /// suggestions sub-millisecond on large files. Returns `true` if re-indexed.
    pub fn index_if_changed(&mut self, doc_version: u64, text: &str) -> bool {
        if self.last_indexed_version == Some(doc_version) {
            return false;
        }
        let window = if text.len() > MAX_INDEX_BYTES {
            let mut end = MAX_INDEX_BYTES;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            &text[..end]
        } else {
            text
        };
        self.index_text(window);
        self.last_indexed_version = Some(doc_version);
        true
    }

    pub fn last_indexed_version(&self) -> Option<u64> {
        self.last_indexed_version
    }

    pub fn vocab_len(&self) -> usize {
        self.vocab.len()
    }

    /// Clears and rebuilds the live index from `text`.
    pub fn index_text(&mut self, text: &str) {
        self.vocab.clear();
        self.bigrams.clear();
        self.trigrams.clear();
        self.tick = 0;

        let mut prev_prev: Option<String> = None;
        let mut prev: Option<String> = None;

        for word in tokenize_words(text) {
            self.record_word(word, prev.as_deref(), prev_prev.as_deref());
            prev_prev = prev;
            prev = Some(word.to_owned());
        }
    }

    /// Records a single word occurrence with optional preceding context for n-gram statistics.
    pub fn record_word(
        &mut self,
        word: &str,
        prev_word: Option<&str>,
        prev_prev_word: Option<&str>,
    ) {
        if word.is_empty() || word.len() > MAX_WORD_BYTES {
            return;
        }
        if !self.vocab.contains_key(word) && self.vocab.len() >= MAX_VOCAB_SIZE {
            return;
        }
        self.tick += 1;
        let entry = self.vocab.entry(word.to_owned()).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.last_seen = self.tick;

        if let Some(prev) = prev_word
            && !prev.is_empty()
            && prev.len() <= MAX_WORD_BYTES
        {
            let prev_lc = prev.to_ascii_lowercase();
            if self.bigrams.contains_key(&prev_lc) || self.bigrams.len() < MAX_VOCAB_SIZE {
                let next_map = self.bigrams.entry(prev_lc.clone()).or_default();
                if next_map.contains_key(word) || next_map.len() < MAX_NGRAM_FOLLOWERS {
                    let c = next_map.entry(word.to_owned()).or_insert(0);
                    *c = c.saturating_add(1);
                }
            }

            if let Some(pp) = prev_prev_word
                && !pp.is_empty()
                && pp.len() <= MAX_WORD_BYTES
            {
                let key = (pp.to_ascii_lowercase(), prev_lc);
                if self.trigrams.contains_key(&key) || self.trigrams.len() < MAX_VOCAB_SIZE {
                    let tri_map = self.trigrams.entry(key).or_default();
                    if tri_map.contains_key(word) || tri_map.len() < MAX_NGRAM_FOLLOWERS {
                        let tc = tri_map.entry(word.to_owned()).or_insert(0);
                        *tc = tc.saturating_add(1);
                    }
                }
            }
        }
    }

    /// Suggests up to `limit` completions matching `prefix` with optional preceding word context.
    pub fn suggest(&self, prefix: &str, prev_word: Option<&str>, limit: usize) -> Vec<String> {
        self.suggest_with_context(prefix, None, prev_word, limit)
    }

    /// Suggests up to `limit` completions using optional trigram (`prev_prev_word`, `prev_word`) context.
    pub fn suggest_with_context(
        &self,
        prefix: &str,
        prev_prev_word: Option<&str>,
        prev_word: Option<&str>,
        limit: usize,
    ) -> Vec<String> {
        if limit == 0 || self.vocab.is_empty() {
            return Vec::new();
        }

        let prev_lc = prev_word
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let tri_key = match (prev_prev_word.filter(|s| !s.is_empty()), prev_lc.as_deref()) {
            (Some(pp), Some(p)) => Some((pp.to_ascii_lowercase(), p.to_owned())),
            _ => None,
        };

        let bigram_map = prev_lc.as_deref().and_then(|p| self.bigrams.get(p));
        let trigram_map = tri_key.as_ref().and_then(|k| self.trigrams.get(k));
        let prefix_lc = prefix.to_ascii_lowercase();

        let mut scored: Vec<(i64, &str)> = Vec::new();

        for (word, stats) in &self.vocab {
            let mut score: i64 = 0;

            if !prefix.is_empty() {
                let Some(fuzzy) = fuzzy_subsequence_score(prefix, word) else {
                    continue;
                };
                score += fuzzy as i64;
                if word.to_ascii_lowercase().starts_with(&prefix_lc) {
                    score += 40;
                }
            }

            // Word frequency boost (bounded, monotonic).
            score += (stats.count.min(64) as i64) * 6;

            // Recency boost: most recently seen words get up to +30.
            let age = self.tick.saturating_sub(stats.last_seen);
            score += (30_i64.saturating_sub(age as i64)).max(0);

            // Bigram next-word boost.
            if let Some(map) = bigram_map
                && let Some(&bg_count) = map.get(word)
            {
                score += 60 + (bg_count.min(32) as i64) * 12;
            }

            // Trigram next-word boost (stronger signal than bigram).
            if let Some(map) = trigram_map
                && let Some(&tg_count) = map.get(word)
            {
                score += 120 + (tg_count.min(32) as i64) * 20;
            }

            // Avoid suggesting the exact word already fully typed when alternatives exist,
            // while still keeping it available if it matches nothing else.
            if !prefix.is_empty() && word == prefix {
                score -= 5;
            }

            scored.push((score, word.as_str()));
        }

        // Deterministic sort: highest score first, then lexicographical ascending.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored.truncate(limit);
        scored.into_iter().map(|(_, w)| w.to_owned()).collect()
    }
}

/// Splits text into word/identifier tokens (alphanumeric + underscore).
fn tokenize_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|s| !s.is_empty())
}

/// Case-insensitive subsequence fuzzy scorer with camelCase and snake_case boundary bonuses.
/// Returns `None` if `query` is not a subsequence of `candidate`.
pub fn fuzzy_subsequence_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    if query.len() > MAX_WORD_BYTES || candidate.len() > MAX_WORD_BYTES * 4 {
        return None;
    }

    let q_chars: Vec<char> = query.chars().collect();
    let c_chars: Vec<char> = candidate.chars().collect();

    let mut qi = 0usize;
    let mut score: i32 = 0;
    let mut prev_match_idx: Option<usize> = None;

    for (ci, &ch) in c_chars.iter().enumerate() {
        if qi >= q_chars.len() {
            break;
        }
        let qch = q_chars[qi];
        if ch.eq_ignore_ascii_case(&qch) {
            score += 10;

            // Exact case match bonus.
            if ch == qch {
                score += 2;
            }

            // Start-of-identifier bonus.
            if ci == 0 {
                score += 15;
            } else {
                let prev = c_chars[ci - 1];
                // snake_case / kebab-case / separator boundary bonus.
                if prev == '_' || prev == '-' {
                    score += 14;
                } else if prev.is_ascii_lowercase() && ch.is_ascii_uppercase() {
                    // camelCase boundary bonus.
                    score += 14;
                }
            }

            // Consecutive match bonus vs gap penalty.
            if let Some(prev_idx) = prev_match_idx {
                let gap = ci - prev_idx - 1;
                if gap == 0 {
                    score += 12;
                } else {
                    score -= (gap as i32).min(8);
                }
            }

            prev_match_idx = Some(ci);
            qi += 1;
        }
    }

    if qi != q_chars.len() {
        return None;
    }

    // Mild preference for tighter/shorter candidates.
    let extra_len = c_chars.len().saturating_sub(q_chars.len()) as i32;
    score -= extra_len.min(20);
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequency_and_recency_ranking() {
        let mut engine = AutocompleteEngine::new();
        engine.index_text("alpha alpha alpha beta gamma");
        let results = engine.suggest("", None, 3);
        assert_eq!(results, vec!["alpha", "gamma", "beta"]);
    }

    #[test]
    fn bigram_and_trigram_prediction() {
        let mut engine = AutocompleteEngine::new();
        engine.index_text("let mut foo let mut foo let const bar fn let mut");
        let bigram = engine.suggest("", Some("mut"), 2);
        assert_eq!(bigram.first().map(String::as_str), Some("foo"));

        let trigram = engine.suggest_with_context("", Some("let"), Some("mut"), 2);
        assert_eq!(trigram.first().map(String::as_str), Some("foo"));
    }

    #[test]
    fn fuzzy_subsequence_prefers_boundaries() {
        let camel_score = fuzzy_subsequence_score("gcb", "getCurrentBranch").unwrap();
        let buried_score = fuzzy_subsequence_score("gcb", "agxcybz").unwrap();
        assert!(camel_score > buried_score);

        let snake_score = fuzzy_subsequence_score("ub", "undo_branch").unwrap();
        let mid_score = fuzzy_subsequence_score("ub", "uxxxxxb").unwrap();
        assert!(snake_score > mid_score);

        assert!(fuzzy_subsequence_score("xyz", "undo_branch").is_none());
    }

    #[test]
    fn suggest_is_deterministic_and_respects_limit() {
        let mut engine = AutocompleteEngine::new();
        engine.index_text("printValue parseValue processVector");
        let s1 = engine.suggest("pv", None, 2);
        let s2 = engine.suggest("pv", None, 2);
        assert_eq!(s1, s2);
        assert_eq!(s1.len(), 2);
    }

    #[test]
    fn index_if_changed_and_vocab_cap() {
        let mut engine = AutocompleteEngine::new();
        assert!(engine.index_if_changed(1, "alpha beta"));
        assert!(!engine.index_if_changed(1, "gamma delta"));
        assert_eq!(engine.last_indexed_version(), Some(1));
        assert!(engine.suggest("a", None, 5).contains(&"alpha".to_owned()));

        // Verify unique vocabulary is capped at MAX_VOCAB_SIZE.
        for i in 0..(MAX_VOCAB_SIZE + 500) {
            let word = format!("tok_{i}");
            engine.record_word(&word, None, None);
        }
        assert!(engine.vocab_len() <= MAX_VOCAB_SIZE);
    }

    #[test]
    fn bounds_ngram_follower_maps() {
        let mut engine = AutocompleteEngine::new();
        for i in 0..300 {
            let w = format!("follow_{i}");
            engine.record_word(&w, Some("lead"), Some("pre"));
        }
        assert!(
            engine
                .bigrams
                .get("lead")
                .is_some_and(|m| m.len() <= MAX_NGRAM_FOLLOWERS)
        );
        assert!(
            engine
                .trigrams
                .get(&("pre".to_owned(), "lead".to_owned()))
                .is_some_and(|m| m.len() <= MAX_NGRAM_FOLLOWERS)
        );
    }
}
