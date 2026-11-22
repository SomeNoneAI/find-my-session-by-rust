use rayon::prelude::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::diagnostics::{environment, store_home, ScanReport};
use crate::error::{FmsError, FmsResult};
use crate::fingerprint::fingerprint_store;
use crate::harnesses::HarnessAdapter;
use crate::models::{PromptListing, PromptOrder, SessionDetail, SessionSummary, UserPrompt};
use crate::registry::{get_adapters, lookup_harness};
use crate::search::{search_summaries, tokenize_query};
use crate::util::{cwd_matches, expand_tilde, parse_since};

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub query: Vec<String>,
    pub harness: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub since: Option<String>,
    pub limit: usize,
    pub deep: bool,
    pub include_archived: bool,
    pub latest: bool,
    pub timeout_secs: f64,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            query: Vec::new(),
            harness: None,
            cwd: None,
            since: None,
            limit: crate::limits::SEARCH_LIMIT_DEFAULT,
            deep: false,
            include_archived: false,
            latest: false,
            timeout_secs: 0.0,
        }
    }
}

#[derive(Debug)]
pub struct SearchOutcome {
    pub results: Vec<SessionSummary>,
    pub timed_out: Option<(f64, usize)>,
}

pub fn gather_summaries_with(
    adapters: &[Arc<dyn HarnessAdapter>],
    report: Option<&ScanReport>,
) -> Vec<SessionSummary> {
    let mut pairs: Vec<(Arc<dyn HarnessAdapter>, PathBuf)> = Vec::new();
    for adapter in adapters {
        let home = adapter.home();
        if !home.is_dir() {
            continue;
        }
        match adapter.iter_session_paths() {
            Ok(paths) => {
                for p in paths {
                    pairs.push((adapter.clone(), p));
                }
            }
            Err(_) => {
                if let Some(rep) = report {
                    rep.note_store_error(adapter.name());
                }
            }
        }
    }
    if let Some(rep) = report {
        rep.add_candidates(pairs.len());
    }
    if pairs.is_empty() {
        return Vec::new();
    }

    let summarize_one =
        |(adapter, path): &(Arc<dyn HarnessAdapter>, PathBuf)| -> Option<SessionSummary> {
            match adapter.summarize(path) {
                Ok(summary) => {
                    if let Some(rep) = report {
                        rep.note_readable();
                    }
                    Some(summary)
                }
                Err(err) => {
                    if let Some(rep) = report {
                        rep.record(adapter.name(), &err, Some(path));
                    }
                    None
                }
            }
        };

    if pairs.len() == 1 {
        return summarize_one(&pairs[0]).into_iter().collect();
    }

    let workers = pairs.len().min(8);
    if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
        pool.install(|| pairs.par_iter().filter_map(summarize_one).collect())
    } else {
        pairs.iter().filter_map(summarize_one).collect()
    }
}

pub fn filter_summaries(
    summaries: Vec<SessionSummary>,
    cwd: Option<&str>,
    since: Option<&str>,
    include_archived: bool,
) -> FmsResult<Vec<SessionSummary>> {
    let threshold = match since {
        Some(s) if !s.is_empty() => Some(parse_since(s, None)?),
        _ => None,
    };
    let mut selected = Vec::with_capacity(summaries.len());
    for summary in summaries {
        if !include_archived && summary.archived {
            continue;
        }
        if let Some(target_cwd) = cwd {
            if !target_cwd.is_empty() && !cwd_matches(&summary.cwd, target_cwd) {
                continue;
            }
        }
        if let Some(th) = threshold {
            if summary.updated < th {
                continue;
            }
        }
        selected.push(summary);
    }
    Ok(selected)
}

pub fn search_sessions_with(
    adapters: &[Arc<dyn HarnessAdapter>],
    opts: &SearchOptions,
    report: Option<&ScanReport>,
) -> FmsResult<SearchOutcome> {
    let gathered = gather_summaries_with(adapters, report);
    let filtered = filter_summaries(
        gathered,
        opts.cwd.as_deref(),
        opts.since.as_deref(),
        opts.include_archived,
    )?;
    let tokens = tokenize_query(&opts.query);
    let by_name: HashMap<&str, &Arc<dyn HarnessAdapter>> =
        adapters.iter().map(|a| (a.name(), a)).collect();

    let deadline = if opts.timeout_secs > 0.0 {
        Some(Instant::now() + Duration::from_secs_f64(opts.timeout_secs))
    } else {
        None
    };

    let deep_matcher = if opts.deep {
        Some(|summary: &SessionSummary, toks: &[String]| -> bool {
            let Some(adapter) = by_name.get(summary.harness.as_str()) else {
                return false;
            };
            adapter.contains(summary, toks).unwrap_or(false)
        })
    } else {
        None
    };

    match search_summaries(
        filtered,
        &tokens,
        opts.deep,
        deep_matcher,
        deadline,
        opts.limit,
        opts.latest,
    ) {
        Ok(results) => Ok(SearchOutcome {
            results,
            timed_out: None,
        }),
        Err(timeout_err) => Ok(SearchOutcome {
            results: timeout_err.partial,
            timed_out: Some((opts.timeout_secs, timeout_err.scanned)),
        }),
    }
}

pub fn search_sessions(
    opts: &SearchOptions,
    report: Option<&ScanReport>,
) -> FmsResult<SearchOutcome> {
    let adapters = get_adapters(opts.harness.as_deref())?;
    search_sessions_with(&adapters, opts, report)
}

pub fn resolve_session_with(
    ref_str: &str,
    adapters: &[Arc<dyn HarnessAdapter>],
) -> FmsResult<(Arc<dyn HarnessAdapter>, SessionSummary)> {
    let path = expand_tilde(ref_str);
    if path.is_file() {
        let adapter = adapters.iter().find(|a| a.owns(&path)).cloned();
        let Some(adapter) = adapter else {
            return Err(FmsError::User(format!(
                "file is not inside a known harness session store: {}",
                path.display()
            )));
        };
        let summary = adapter.summarize(&path)?;
        return Ok((adapter, summary));
    }

    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.contains('#') {
            let raw_str = path.to_string_lossy();
            let base = PathBuf::from(raw_str.split('#').next().unwrap_or(""));
            if base.is_file() {
                if let Some(adapter) = adapters.iter().find(|a| a.owns(&base)).cloned() {
                    let summary = adapter.summarize(&path)?;
                    return Ok((adapter, summary));
                }
            }
        }
    }

    let (scoped_adapters, prefix_raw): (Vec<Arc<dyn HarnessAdapter>>, &str) =
        if let Some((harness_name, rest)) = ref_str.split_once(':') {
            let found = adapters
                .iter()
                .find(|a| {
                    a.name().eq_ignore_ascii_case(harness_name.trim())
                        || a.aliases()
                            .iter()
                            .any(|al| al.eq_ignore_ascii_case(harness_name.trim()))
                })
                .cloned();
            let adapter = match found {
                Some(a) => a,
                None => lookup_harness(harness_name)?,
            };
            (vec![adapter], rest)
        } else {
            (adapters.to_vec(), ref_str)
        };

    let prefix = prefix_raw.trim();
    if prefix.chars().count() < 4 {
        return Err(FmsError::User(format!(
            "session ref '{ref_str}' is too short; use at least 4 characters, \
             for example qoder-cn:3f2a9c1d"
        )));
    }

    let mut matches: Vec<(Arc<dyn HarnessAdapter>, SessionSummary)> = Vec::new();
    for adapter in &scoped_adapters {
        if let Ok(found) = adapter.find(prefix) {
            for summary in found {
                matches.push((adapter.clone(), summary));
            }
        }
    }

    if matches.is_empty() {
        return Err(FmsError::User(format!(
            "no session matched '{ref_str}'. Run 'fms search {prefix}' to look it up."
        )));
    }

    if matches.len() > 1 {
        let prefix_lower = prefix.to_lowercase();
        let exact: Vec<_> = matches
            .iter()
            .filter(|(_, s)| s.session_id.to_lowercase() == prefix_lower)
            .cloned()
            .collect();
        if exact.len() == 1 {
            return Ok(exact.into_iter().next().unwrap());
        }
        matches.sort_by(|a, b| b.1.updated.cmp(&a.1.updated));
        let candidates: Vec<String> = matches.iter().take(8).map(|(_, s)| s.short_ref()).collect();
        return Err(FmsError::User(format!(
            "session ref '{ref_str}' is ambiguous; candidates: {}",
            candidates.join(", ")
        )));
    }

    Ok(matches.into_iter().next().unwrap())
}

pub fn resolve_session(
    ref_str: &str,
    harness: Option<&[String]>,
) -> FmsResult<(Arc<dyn HarnessAdapter>, SessionSummary)> {
    let adapters = get_adapters(harness)?;
    resolve_session_with(ref_str, &adapters)
}

pub fn load_session(ref_str: &str, harness: Option<&[String]>) -> FmsResult<SessionDetail> {
    let (adapter, summary) = resolve_session(ref_str, harness)?;
    adapter.load(&summary)
}

pub type PromptPage = (Vec<(usize, UserPrompt)>, usize, bool);

pub fn collect_prompt_page(
    adapter: &dyn HarnessAdapter,
    summary: &SessionSummary,
    offset: usize,
    limit: usize,
    order: PromptOrder,
) -> FmsResult<PromptPage> {
    let iter = adapter.iter_prompts(summary)?;
    if order == PromptOrder::Newest && limit > 0 {
        let cap = offset.saturating_add(limit);
        let mut window: VecDeque<(usize, UserPrompt)> = VecDeque::with_capacity(cap.min(4096));
        let mut total = 0usize;
        for prompt in iter {
            total += 1;
            if window.len() == cap {
                window.pop_front();
            }
            window.push_back((total, prompt));
        }
        if offset >= total {
            return Ok((Vec::new(), total, false));
        }
        let mut items: Vec<(usize, UserPrompt)> = window.into_iter().collect();
        if offset > 0 {
            let keep = items.len().saturating_sub(offset);
            items.truncate(keep);
        }
        items.reverse();
        return Ok((items, total, offset.saturating_add(limit) < total));
    }

    let mut selected: Vec<(usize, UserPrompt)> = Vec::new();
    let mut total = 0usize;
    if limit == 0 {
        for prompt in iter {
            total += 1;
            selected.push((total, prompt));
        }
        if offset >= total {
            return Ok((Vec::new(), total, false));
        }
        selected = selected.into_iter().skip(offset).collect();
    } else {
        let first = offset.saturating_add(1);
        let last = offset.saturating_add(limit);
        for prompt in iter {
            total += 1;
            if total >= first && total <= last {
                selected.push((total, prompt));
            }
        }
    }

    if order == PromptOrder::Newest {
        selected.reverse();
    }
    let has_more = limit > 0 && offset.saturating_add(limit) < total;
    Ok((selected, total, has_more))
}

pub fn list_prompts_with(
    adapters: &[Arc<dyn HarnessAdapter>],
    ref_str: &str,
    offset: usize,
    limit: usize,
    order: PromptOrder,
    count_only: bool,
) -> FmsResult<PromptListing> {
    let (adapter, summary) = resolve_session_with(ref_str, adapters)?;
    if count_only {
        let total = adapter.iter_prompts(&summary)?.count();
        return Ok(PromptListing {
            summary,
            prompts: Vec::new(),
            total,
            offset,
            limit,
            order,
            has_more: false,
            count_only: true,
        });
    }
    let (prompts, total, has_more) =
        collect_prompt_page(adapter.as_ref(), &summary, offset, limit, order)?;
    Ok(PromptListing {
        summary,
        prompts,
        total,
        offset,
        limit,
        order,
        has_more,
        count_only: false,
    })
}

pub fn list_prompts(
    ref_str: &str,
    harness: Option<&[String]>,
    offset: usize,
    limit: usize,
    order: PromptOrder,
    count_only: bool,
) -> FmsResult<PromptListing> {
    let adapters = get_adapters(harness)?;
    list_prompts_with(&adapters, ref_str, offset, limit, order, count_only)
}

pub fn stats_with(
    adapters: &[Arc<dyn HarnessAdapter>],
    cwd: Option<&str>,
    since: Option<&str>,
    include_archived: bool,
) -> FmsResult<Vec<Value>> {
    let gathered = gather_summaries_with(adapters, None);
    let filtered = filter_summaries(gathered, cwd, since, include_archived)?;
    let by_name: HashMap<&str, &Arc<dyn HarnessAdapter>> =
        adapters.iter().map(|a| (a.name(), a)).collect();

    #[derive(Default)]
    struct Acc {
        sessions: usize,
        sessions_with_usage: usize,
        tokens_input: Option<u64>,
        tokens_output: Option<u64>,
        tokens_cache_read: Option<u64>,
        cost_usd: Option<f64>,
    }

    let mut rows: BTreeMap<String, Acc> = BTreeMap::new();
    for summary in &filtered {
        let entry = rows.entry(summary.harness.clone()).or_default();
        entry.sessions += 1;
        let Some(adapter) = by_name.get(summary.harness.as_str()) else {
            continue;
        };
        let Ok(Some(usage)) = adapter.usage_summary(summary) else {
            continue;
        };
        if usage.is_empty() {
            continue;
        }
        entry.sessions_with_usage += 1;
        if let Some(v) = usage.tokens_input {
            entry.tokens_input = Some(entry.tokens_input.unwrap_or(0) + v);
        }
        if let Some(v) = usage.tokens_output {
            entry.tokens_output = Some(entry.tokens_output.unwrap_or(0) + v);
        }
        if let Some(v) = usage.tokens_cache_read {
            entry.tokens_cache_read = Some(entry.tokens_cache_read.unwrap_or(0) + v);
        }
        if let Some(c) = usage.cost {
            entry.cost_usd = Some(entry.cost_usd.unwrap_or(0.0) + c);
        }
    }

    Ok(rows
        .into_iter()
        .map(|(harness, acc)| {
            json!({
                "harness": harness,
                "sessions": acc.sessions,
                "sessions_with_usage": acc.sessions_with_usage,
                "tokens_input": acc.tokens_input,
                "tokens_output": acc.tokens_output,
                "tokens_cache_read": acc.tokens_cache_read,
                "cost_usd": acc.cost_usd,
            })
        })
        .collect())
}

pub fn stats(
    harness: Option<&[String]>,
    cwd: Option<&str>,
    since: Option<&str>,
    include_archived: bool,
) -> FmsResult<Vec<Value>> {
    let adapters = get_adapters(harness)?;
    stats_with(&adapters, cwd, since, include_archived)
}

fn fingerprint_paths(adapter: &dyn HarnessAdapter) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let Ok(candidates) = adapter.iter_session_paths() else {
        return paths;
    };
    for cand in candidates {
        let target = if cand.is_file() {
            cand
        } else {
            let raw = cand.to_string_lossy();
            PathBuf::from(raw.split('#').next().unwrap_or(""))
        };
        let Ok(real) = std::fs::canonicalize(&target) else {
            continue;
        };
        if !real.is_file() || !seen.insert(real.clone()) {
            continue;
        }
        paths.push(real);
    }
    paths
}

pub fn doctor_with(adapters: &[Arc<dyn HarnessAdapter>], fingerprint: bool) -> Value {
    let mut payload = environment();
    let mut stores = Vec::new();
    for adapter in adapters {
        let report = ScanReport::new();
        let home = adapter.home();
        let present = home.is_dir();
        if present {
            gather_summaries_with(std::slice::from_ref(adapter), Some(&report));
        }
        let (candidates, readable, skipped) = report.counts();
        let mut store = serde_json::Map::new();
        store.insert("harness".into(), json!(adapter.name()));
        store.insert("variants".into(), json!(adapter.variants()));
        store.insert("store".into(), json!(adapter.store_hint()));
        store.insert("home".into(), json!(store_home(&home)));
        store.insert("present".into(), json!(present));
        store.insert("candidates".into(), json!(candidates));
        store.insert("readable".into(), json!(readable));
        store.insert("skipped".into(), json!(skipped));
        store.insert("issues".into(), Value::Array(report.issue_dicts()));
        if fingerprint && present {
            store.insert(
                "fingerprint".into(),
                fingerprint_store(&fingerprint_paths(adapter.as_ref())),
            );
        }
        stores.push(Value::Object(store));
    }
    if let Value::Object(ref mut map) = payload {
        map.insert("stores".into(), Value::Array(stores));
    }
    payload
}

pub fn doctor(harness: Option<&[String]>, fingerprint: bool) -> FmsResult<Value> {
    let adapters = get_adapters(harness)?;
    Ok(doctor_with(&adapters, fingerprint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Exchange, TodoItem, ToolCall, UsageSummary};
    use crate::util::parse_timestamp_str;
    use std::collections::BTreeMap;
    use std::path::Path;
    use tempfile::TempDir;

    struct MockAdapter {
        root: PathBuf,
    }

    impl HarnessAdapter for MockAdapter {
        fn name(&self) -> &'static str {
            "mock"
        }
        fn aliases(&self) -> &'static [&'static str] {
            &["mock", "mk"]
        }
        fn variants(&self) -> &'static str {
            "cli"
        }
        fn store_hint(&self) -> &'static str {
            "~/.mock"
        }
        fn home(&self) -> PathBuf {
            self.root.clone()
        }
        fn session_roots(&self) -> Vec<PathBuf> {
            vec![self.root.clone()]
        }
        fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
            let mut out = Vec::new();
            for entry in std::fs::read_dir(&self.root)? {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    out.push(path);
                }
            }
            out.sort();
            Ok(out)
        }
        fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
            let id = self.session_id_for(path);
            let archived = id.contains("arch");
            Ok(SessionSummary {
                harness: "mock".into(),
                session_id: id.clone(),
                path: path.to_path_buf(),
                cwd: "/Users/example/repo".into(),
                updated: parse_timestamp_str("2026-10-20T10:00:00Z").unwrap(),
                title: format!("Task for {id}"),
                first_prompt: format!("First prompt {id}"),
                last_prompt: format!("Last prompt {id}"),
                started: parse_timestamp_str("2026-10-20T09:00:00Z"),
                branch: "main".into(),
                model: "mock-model".into(),
                entrypoint: "cli".into(),
                version: "1.0".into(),
                size_bytes: std::fs::metadata(path)?.len(),
                variants: "cli".into(),
                archived,
                ref_id: String::new(),
            })
        }
        fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
            Ok(SessionDetail {
                summary: summary.clone(),
                compact_summary: "Compact state".into(),
                todos: vec![TodoItem {
                    id: Some("1".into()),
                    subject: "Ship M0".into(),
                    description: Some(String::new()),
                    status: "pending".into(),
                }],
                exchanges: vec![Exchange {
                    user_text: summary.first_prompt.clone(),
                    timestamp: summary.started,
                    assistant_texts: vec!["Done.".into()],
                    tools: vec![ToolCall {
                        name: "Edit".into(),
                        detail: "src/lib.rs".into(),
                        timestamp: Some(summary.updated),
                    }],
                }],
                edited_files: Vec::new(),
                tool_counts: BTreeMap::from([("Edit".into(), 1)]),
                recent_tools: Vec::new(),
                turn_count: 1,
            })
        }
        fn iter_prompts(
            &self,
            _summary: &SessionSummary,
        ) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
            let items = (1..=5).map(|i| UserPrompt {
                text: format!("Prompt #{i}"),
                timestamp: parse_timestamp_str("2026-10-20T09:00:00Z"),
            });
            Ok(Box::new(items))
        }
        fn usage_summary(&self, _summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
            Ok(Some(UsageSummary {
                tokens_input: Some(100),
                tokens_output: Some(50),
                tokens_cache_read: Some(25),
                cost: Some(0.0125),
            }))
        }
    }

    #[test]
    fn full_service_pipeline_works_with_mock_adapter() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("abcd1111.jsonl"), "{\"type\":\"user\"}\n").unwrap();
        std::fs::write(tmp.path().join("arch2222.jsonl"), "{\"type\":\"user\"}\n").unwrap();

        let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(MockAdapter {
            root: tmp.path().to_path_buf(),
        })];

        // Default excludes archived
        let out = search_sessions_with(&adapters, &SearchOptions::default(), None).unwrap();
        assert_eq!(out.results.len(), 1);
        assert_eq!(out.results[0].session_id, "abcd1111");

        // Include archived
        let opts_arch = SearchOptions {
            include_archived: true,
            ..Default::default()
        };
        let out_arch = search_sessions_with(&adapters, &opts_arch, None).unwrap();
        assert_eq!(out_arch.results.len(), 2);

        // Newest-first prompt paging preserves 1-based chronological index
        let page =
            list_prompts_with(&adapters, "mock:abcd", 1, 2, PromptOrder::Newest, false).unwrap();
        assert_eq!(page.total, 5);
        assert!(page.has_more);
        let indices: Vec<usize> = page.prompts.iter().map(|(i, _)| *i).collect();
        assert_eq!(indices, vec![4, 3]);

        // Stats aggregation
        let st = stats_with(&adapters, None, None, false).unwrap();
        assert_eq!(st[0]["sessions"], 1);
        assert_eq!(st[0]["tokens_input"], 100);

        // Doctor with fingerprint
        let doc = doctor_with(&adapters, true);
        assert_eq!(doc["stores"][0]["candidates"], 2);
        assert_eq!(doc["stores"][0]["readable"], 2);
        assert_eq!(
            doc["stores"][0]["fingerprint"]["kinds"]["jsonl"]["files"],
            2
        );
    }
}
