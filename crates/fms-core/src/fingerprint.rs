//! Opt-in redacted shape fingerprints for `fms doctor --fingerprint`.
//!
//! Emits layout kinds, top-level field names with value JSON types and counts,
//! and SQLite table/column schemas with row counts — never prompts, paths, IDs,
//! timestamps, or any free-form session values.

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::sqlite_ro::open_readonly;
use crate::util::load_json_object;
use crate::zstd_io::decompress_head;

pub const HEAD_BYTES: usize = 2_000_000;
pub const JSON_DOC_BYTES: usize = 8_000_000;
pub const MAX_RECORDS_PER_FILE: usize = 200;
pub const MAX_FIELDS: usize = 64;
pub const MAX_TABLES: usize = 32;
pub const MAX_COLUMNS: usize = 64;

const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
const ZSTD_MAGIC: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd];

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

#[derive(Default)]
struct KindEntry {
    files: usize,
    unreadable: usize,
    records: usize,
    records_unparsed: Option<usize>,
    fields: Option<BTreeMap<String, BTreeMap<String, usize>>>,
    truncated_fields: bool,
    tables: Option<Vec<Value>>,
    truncated_tables: bool,
}

impl KindEntry {
    fn add_record(&mut self, record: &Map<String, Value>) {
        let fields = self.fields.get_or_insert_with(BTreeMap::new);
        for (key, value) in record {
            if !fields.contains_key(key) && fields.len() >= MAX_FIELDS {
                self.truncated_fields = true;
                continue;
            }
            let type_counts = fields.entry(key.clone()).or_default();
            *type_counts
                .entry(json_type_name(value).to_string())
                .or_insert(0) += 1;
        }
        self.records += 1;
    }

    fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("files".into(), json!(self.files));
        if self.unreadable > 0 {
            obj.insert("unreadable".into(), json!(self.unreadable));
        }
        if let Some(tables) = &self.tables {
            obj.insert("records".into(), json!(self.records));
            obj.insert("tables".into(), Value::Array(tables.clone()));
            if self.truncated_tables {
                obj.insert("truncated_tables".into(), json!(true));
            }
        } else if let Some(fields) = &self.fields {
            obj.insert("records".into(), json!(self.records));
            if let Some(unparsed) = self.records_unparsed {
                obj.insert("records_unparsed".into(), json!(unparsed));
            }
            obj.insert("fields".into(), json!(fields));
            if self.truncated_fields {
                obj.insert("truncated_fields".into(), json!(true));
            }
        } else if let Some(unparsed) = self.records_unparsed {
            obj.insert("records_unparsed".into(), json!(unparsed));
        }
        Value::Object(obj)
    }
}

fn jsonl_records(entry: &mut KindEntry, data: &[u8]) {
    let slice = if data.len() >= HEAD_BYTES && !data.ends_with(b"\n") {
        match data.iter().rposition(|&b| b == b'\n') {
            Some(pos) => &data[..=pos],
            None => data,
        }
    } else {
        data
    };

    let mut counted = 0usize;
    for raw in slice.split(|&b| b == b'\n') {
        if raw.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        counted += 1;
        if counted > MAX_RECORDS_PER_FILE {
            break;
        }
        if let Some(record) = load_json_object(raw) {
            entry.add_record(&record);
        } else {
            *entry.records_unparsed.get_or_insert(0) += 1;
        }
    }
}

fn json_records(entry: &mut KindEntry, text: &str) -> bool {
    let Ok(doc) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    match doc {
        Value::Object(map) => {
            entry.add_record(&map);
            true
        }
        Value::Array(items) => {
            for elem in items.iter().take(MAX_RECORDS_PER_FILE) {
                if let Value::Object(map) = elem {
                    entry.add_record(map);
                } else {
                    *entry.records_unparsed.get_or_insert(0) += 1;
                }
            }
            true
        }
        _ => true,
    }
}

fn parses_as_json(data: &[u8]) -> bool {
    let text = String::from_utf8_lossy(data);
    serde_json::from_str::<Value>(&text).is_ok()
}

fn text_kind(head: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(head);
    for line in text.lines() {
        if !line.trim().is_empty() {
            if load_json_object(line.as_bytes()).is_some() {
                return "jsonl";
            }
            break;
        }
    }
    if serde_json::from_str::<Value>(&text).is_ok() {
        "json"
    } else {
        "text"
    }
}

fn read_doc(path: &Path, head: &[u8]) -> Vec<u8> {
    let Ok(meta) = std::fs::metadata(path) else {
        return head.to_vec();
    };
    let size = meta.len() as usize;
    if head.len() < size && size <= JSON_DOC_BYTES {
        if let Ok(file) = File::open(path) {
            let mut out = Vec::with_capacity(size);
            if file
                .take(JSON_DOC_BYTES as u64)
                .read_to_end(&mut out)
                .is_ok()
            {
                return out;
            }
        }
    }
    head.to_vec()
}

fn record_textlike(kinds: &mut BTreeMap<String, KindEntry>, kind: &str, data: &[u8]) -> bool {
    let entry = kinds.entry(kind.to_string()).or_default();
    if kind == "json" {
        let text = String::from_utf8_lossy(data);
        if !json_records(entry, &text) {
            return false;
        }
    } else if kind == "jsonl" {
        entry.records_unparsed.get_or_insert(0);
        jsonl_records(entry, data);
    }
    entry.files += 1;
    true
}

fn sqlite_shape(path: &Path) -> Option<(usize, Vec<Value>, bool)> {
    let conn = open_readonly(path, 1000).ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' \
             AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
        )
        .ok()?;
    let names: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .ok()?
        .filter_map(Result::ok)
        .collect();

    let truncated = names.len() > MAX_TABLES;
    let mut tables = Vec::new();
    let mut total_rows = 0usize;

    for name in names.into_iter().take(MAX_TABLES) {
        let quoted = format!("\"{}\"", name.replace('"', "\"\""));
        let mut columns = Vec::new();
        if let Ok(mut col_stmt) = conn.prepare(&format!("PRAGMA table_info({quoted})")) {
            if let Ok(iter) = col_stmt.query_map([], |row| {
                let col_name: String = row.get(1)?;
                let col_type: Option<String> = row.get(2)?;
                Ok(json!({
                    "name": col_name,
                    "type": col_type.unwrap_or_default(),
                }))
            }) {
                for col in iter.flatten().take(MAX_COLUMNS) {
                    columns.push(col);
                }
            }
        }
        let rows: usize = conn
            .query_row(&format!("SELECT COUNT(*) FROM {quoted}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|n| n.max(0) as usize)
            .unwrap_or(0);
        total_rows += rows;
        tables.push(json!({
            "name": name,
            "rows": rows,
            "columns": columns,
        }));
    }
    Some((total_rows, tables, truncated))
}

fn fingerprint_file(path: &Path, kinds: &mut BTreeMap<String, KindEntry>) -> std::io::Result<()> {
    let file = File::open(path)?;
    let mut head = Vec::new();
    file.take(HEAD_BYTES as u64).read_to_end(&mut head)?;

    if head.starts_with(SQLITE_MAGIC) {
        let shape = sqlite_shape(path);
        let entry = kinds.entry("sqlite".to_string()).or_default();
        entry.files += 1;
        match shape {
            None => entry.unreadable += 1,
            Some((records, tables, truncated)) => {
                entry.records += records;
                entry.tables.get_or_insert_with(Vec::new).extend(tables);
                if truncated {
                    entry.truncated_tables = true;
                }
            }
        }
        return Ok(());
    }

    if head.starts_with(ZSTD_MAGIC) {
        match decompress_head(path, HEAD_BYTES) {
            Ok(inner) => {
                if inner.iter().all(|b| b.is_ascii_whitespace()) || inner.contains(&0) {
                    kinds.entry("binary".to_string()).or_default().files += 1;
                } else {
                    let kind = text_kind(&inner);
                    record_textlike(kinds, kind, &inner);
                }
            }
            Err(_) => {
                kinds.entry("binary".to_string()).or_default().files += 1;
            }
        }
        return Ok(());
    }

    if head.iter().all(|b| b.is_ascii_whitespace()) {
        kinds.entry("empty".to_string()).or_default().files += 1;
        return Ok(());
    }

    if path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("json"))
        .unwrap_or(false)
    {
        let data = read_doc(path, &head);
        let kind = if parses_as_json(&data) {
            "json"
        } else {
            "text"
        };
        record_textlike(kinds, kind, &data);
        return Ok(());
    }

    if head.contains(&0) {
        kinds.entry("binary".to_string()).or_default().files += 1;
        return Ok(());
    }

    let kind = text_kind(&head);
    record_textlike(kinds, kind, &head);
    Ok(())
}

pub fn fingerprint_store(paths: &[PathBuf]) -> Value {
    let mut kinds: BTreeMap<String, KindEntry> = BTreeMap::new();
    for path in paths {
        if fingerprint_file(path, &mut kinds).is_err() {
            kinds.entry("unreadable".to_string()).or_default().files += 1;
        }
    }
    let rendered_kinds: Map<String, Value> = kinds
        .into_iter()
        .map(|(k, v)| (k, v.to_json_value()))
        .collect();
    json!({
        "bounds": {
            "head_bytes": HEAD_BYTES,
            "records_per_file": MAX_RECORDS_PER_FILE,
            "fields_per_kind": MAX_FIELDS,
        },
        "kinds": rendered_kinds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn fingerprints_jsonl_without_leaking_values() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("chat.jsonl");
        let mut f = File::create(&file).unwrap();
        writeln!(
            f,
            r#"{{"type":"user","secret":"SUPER_SECRET_TOKEN","count":3,"ratio":1.5,"ok":true}}"#
        )
        .unwrap();

        let fp = fingerprint_store(&[file]);
        let dumped = serde_json::to_string(&fp).unwrap();
        assert!(!dumped.contains("SUPER_SECRET_TOKEN"));
        assert_eq!(fp["kinds"]["jsonl"]["files"], 1);
        assert_eq!(fp["kinds"]["jsonl"]["records"], 1);
        assert_eq!(fp["kinds"]["jsonl"]["fields"]["count"]["int"], 1);
        assert_eq!(fp["kinds"]["jsonl"]["fields"]["ratio"]["float"], 1);
        assert_eq!(fp["kinds"]["jsonl"]["fields"]["ok"]["bool"], 1);
        assert_eq!(fp["kinds"]["jsonl"]["fields"]["secret"]["str"], 1);
    }
}
