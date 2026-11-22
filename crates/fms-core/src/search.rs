use chrono::{DateTime, Utc};
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::time::Instant;

use crate::models::SessionSummary;
use crate::util::normalize_text;

pub fn tokenize_query(parts: &[String]) -> Vec<String> {
    let joined = parts.join(" ");
    normalize_text(&joined)
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn other_field(summary: &SessionSummary) -> String {
    let parent_name = summary
        .path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    normalize_text(&format!(
        "{} {} {} {} {}",
        summary.branch, summary.model, summary.entrypoint, summary.version, parent_name
    ))
}

pub fn score_summary(summary: &SessionSummary, tokens: &[String]) -> Option<i32> {
    if tokens.is_empty() {
        return Some(0);
    }
    let session_id = normalize_text(&summary.session_id);
    let cwd = normalize_text(&summary.cwd);
    let title = normalize_text(&summary.title);
    let first = normalize_text(&summary.first_prompt);
    let last = normalize_text(&summary.last_prompt);
    let other = other_field(summary);

    let mut score = 0i32;
    for token in tokens {
        let mut best = 0i32;
        if session_id.contains(token.as_str()) {
            best = if session_id.starts_with(token.as_str()) {
                200
            } else {
                100
            };
        }
        if cwd.contains(token.as_str()) {
            best = best.max(80);
        }
        if title.contains(token.as_str()) || last.contains(token.as_str()) {
            best = best.max(60);
        }
        if first.contains(token.as_str()) {
            best = best.max(50);
        }
        if other.contains(token.as_str()) {
            best = best.max(10);
        }
        if best == 0 {
            return None;
        }
        score += best;
    }
    Some(score)
}

pub fn explain_score(
    summary: &SessionSummary,
    tokens: &[String],
) -> Option<Vec<(String, &'static str, i32)>> {
    if tokens.is_empty() {
        return Some(Vec::new());
    }
    let session_id = normalize_text(&summary.session_id);
    let cwd = normalize_text(&summary.cwd);
    let title = normalize_text(&summary.title);
    let first = normalize_text(&summary.first_prompt);
    let last = normalize_text(&summary.last_prompt);
    let other = other_field(summary);

    let mut breakdown = Vec::with_capacity(tokens.len());
    for token in tokens {
        let mut best = 0i32;
        let mut field = "";
        if session_id.contains(token.as_str()) {
            let pts = if session_id.starts_with(token.as_str()) {
                200
            } else {
                100
            };
            if pts > best {
                best = pts;
                field = "session_id";
            }
        }
        if cwd.contains(token.as_str()) && 80 > best {
            best = 80;
            field = "cwd";
        }
        if (title.contains(token.as_str()) || last.contains(token.as_str())) && 60 > best {
            best = 60;
            field = "title/last_prompt";
        }
        if first.contains(token.as_str()) && 50 > best {
            best = 50;
            field = "first_prompt";
        }
        if other.contains(token.as_str()) && 10 > best {
            best = 10;
            field = "other";
        }
        if best == 0 {
            return None;
        }
        breakdown.push((token.clone(), field, best));
    }
    Some(breakdown)
}

#[derive(Debug)]
pub struct DeepTimeout {
    pub partial: Vec<SessionSummary>,
    pub scanned: usize,
}

struct RankedEntry {
    score: i32,
    updated: DateTime<Utc>,
    seq: usize,
    summary: SessionSummary,
}

impl PartialEq for RankedEntry {
    fn eq(&self, other: &Self) -> bool {
        self.score == other.score && self.updated == other.updated && self.seq == other.seq
    }
}

impl Eq for RankedEntry {}

impl PartialOrd for RankedEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.score, self.updated, Reverse(self.seq)).cmp(&(
            other.score,
            other.updated,
            Reverse(other.seq),
        ))
    }
}

/// Rank summaries by relevance `(score, updated)` (or purely by `updated` when `latest_mode` is true).
///
/// Intentional Rust improvement over Python: when `latest_mode` is true with a non-empty query,
/// all matching candidates are ranked by `updated` descending before applying `limit`, rather
/// than truncating to score Top-K first.
pub fn search_summaries<F>(
    summaries: Vec<SessionSummary>,
    tokens: &[String],
    deep: bool,
    mut deep_match: Option<F>,
    deadline: Option<Instant>,
    limit: usize,
    latest_mode: bool,
) -> Result<Vec<SessionSummary>, DeepTimeout>
where
    F: FnMut(&SessionSummary, &[String]) -> bool,
{
    if tokens.is_empty() {
        let mut items = summaries;
        items.sort_by(|a, b| b.updated.cmp(&a.updated));
        if limit > 0 {
            items.truncate(limit);
        }
        return Ok(items);
    }

    let mut heap: BinaryHeap<Reverse<RankedEntry>> = BinaryHeap::new();
    let mut all_matches: Vec<RankedEntry> = Vec::new();
    let mut seq = 0usize;
    let mut scanned = 0usize;

    let finalize = |heap: BinaryHeap<Reverse<RankedEntry>>,
                    mut all: Vec<RankedEntry>,
                    limit: usize,
                    latest: bool|
     -> Vec<SessionSummary> {
        if limit > 0 {
            let mut items: Vec<RankedEntry> = heap.into_iter().map(|Reverse(e)| e).collect();
            items.sort_by(|a, b| {
                if latest {
                    b.updated.cmp(&a.updated)
                } else {
                    (b.score, b.updated).cmp(&(a.score, a.updated))
                }
            });
            items.into_iter().map(|e| e.summary).collect()
        } else {
            all.sort_by(|a, b| {
                if latest {
                    b.updated.cmp(&a.updated)
                } else {
                    (b.score, b.updated).cmp(&(a.score, a.updated))
                }
            });
            all.into_iter().map(|e| e.summary).collect()
        }
    };

    for summary in summaries {
        let mut score = score_summary(&summary, tokens);
        if score.is_none() && deep {
            if let Some(matcher) = deep_match.as_mut() {
                if let Some(dl) = deadline {
                    if Instant::now() >= dl {
                        return Err(DeepTimeout {
                            partial: finalize(heap, all_matches, limit, latest_mode),
                            scanned,
                        });
                    }
                }
                scanned += 1;
                if matcher(&summary, tokens) {
                    score = Some(1);
                }
            }
        }

        if let Some(sc) = score {
            // In latest_mode, use uniform rank key (0, updated) so top-K heap keeps the newest matches!
            let effective_score = if latest_mode { 0 } else { sc };
            let entry = RankedEntry {
                score: effective_score,
                updated: summary.updated,
                seq,
                summary,
            };
            seq += 1;
            if limit > 0 {
                if heap.len() < limit {
                    heap.push(Reverse(entry));
                } else if let Some(min_top) = heap.peek() {
                    if entry > min_top.0 {
                        heap.pop();
                        heap.push(Reverse(entry));
                    }
                }
            } else {
                all_matches.push(entry);
            }
        }
    }

    Ok(finalize(heap, all_matches, limit, latest_mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::parse_timestamp_str;
    use std::path::PathBuf;

    fn make_summary(id: &str, title: &str, updated: &str) -> SessionSummary {
        SessionSummary {
            harness: "demo".into(),
            session_id: id.into(),
            path: PathBuf::from(format!("/tmp/{id}.jsonl")),
            cwd: "/Users/example/app".into(),
            updated: parse_timestamp_str(updated).unwrap(),
            title: title.into(),
            first_prompt: title.into(),
            last_prompt: title.into(),
            started: None,
            branch: "main".into(),
            model: "demo-1".into(),
            entrypoint: "cli".into(),
            version: "1.0".into(),
            size_bytes: 100,
            variants: "cli".into(),
            archived: false,
            ref_id: String::new(),
        }
    }

    #[test]
    fn latest_mode_prefers_newest_match_over_higher_relevance_score() {
        // Older session matches session_id prefix (200 pts); newer matches title (60 pts).
        let older_high_score = make_summary("oauth111", "unrelated", "2026-10-01T10:00:00Z");
        let newer_low_score = make_summary("bbbb2222", "Fix oauth refresh", "2026-10-20T10:00:00Z");

        let tokens = tokenize_query(&["oauth".into()]);

        let by_search = search_summaries(
            vec![older_high_score.clone(), newer_low_score.clone()],
            &tokens,
            false,
            None::<fn(&SessionSummary, &[String]) -> bool>,
            None,
            1,
            false,
        )
        .unwrap();
        assert_eq!(by_search[0].session_id, "oauth111");

        let by_latest = search_summaries(
            vec![older_high_score, newer_low_score],
            &tokens,
            false,
            None::<fn(&SessionSummary, &[String]) -> bool>,
            None,
            1,
            true,
        )
        .unwrap();
        assert_eq!(by_latest[0].session_id, "bbbb2222");
    }
}
