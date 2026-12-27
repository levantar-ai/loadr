//! Files that scripts read in parts (`loadr/fs`, `loadr/csv`). All VUs share one copy.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use loadr_core::script::test_file;
use parking_lot::Mutex;
use serde_json::{json, Value};

/// Contents by real path.
#[derive(Debug, Default)]
pub struct Files(Mutex<HashMap<String, Arc<[u8]>>>);

impl Files {
    /// Read `path` unless another VU has. Gives its real path and size, or `error` and
    /// `kind`.
    pub fn open(&self, base_dir: &Path, path: &str) -> Value {
        let failed = |kind: &str, error: String| json!({ "kind": kind, "error": error });
        if path.is_empty() {
            return failed("TypeError", "the path is empty".into());
        }
        let file = match test_file(base_dir, path) {
            Ok(file) => file,
            Err(e) if base_dir.join(path).exists() => return failed("ForbiddenError", e),
            Err(e) => return failed("NotFoundError", e),
        };
        if file.is_dir() {
            return failed("InvalidResourceError", "it is a directory".into());
        }
        let name = file.to_string_lossy().into_owned();
        let mut files = self.0.lock();
        if !files.contains_key(&name) {
            match std::fs::read(&file) {
                Ok(bytes) => files.insert(name.clone(), bytes.into()),
                Err(e) => return failed("InvalidResourceError", e.to_string()),
            };
        }
        json!({ "path": name, "size": files[&name].len() })
    }

    fn rest(&self, path: &str, offset: usize) -> Option<(Arc<[u8]>, usize)> {
        let file = self.0.lock().get(path).cloned()?;
        let offset = offset.min(file.len());
        Some((file, offset))
    }

    /// Up to `length` bytes from `offset` of a file that is open.
    pub fn read(&self, path: &str, offset: usize, length: usize) -> Option<Vec<u8>> {
        let (file, offset) = self.rest(path, offset)?;
        let end = offset.saturating_add(length).min(file.len());
        Some(file[offset..end].to_vec())
    }

    /// Up to `count` CSV records from `offset`, where the next ones start, and why there
    /// are no more, if that is an error. Every record must have `width` fields unless
    /// that is 0.
    pub fn records(
        &self,
        path: &str,
        offset: usize,
        delimiter: u8,
        width: usize,
        count: usize,
    ) -> Option<Value> {
        let (file, offset) = self.rest(path, offset)?;
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(delimiter)
            .buffer_capacity((file.len() - offset).clamp(1, 64 * 1024))
            .from_reader(&file[offset..]);
        let mut records: Vec<Vec<String>> = Vec::new();
        let mut error = None;
        let mut width = width;
        let mut record = csv::ByteRecord::new();
        while records.len() < count {
            match reader.read_byte_record(&mut record) {
                Ok(true) if width != 0 && record.len() != width => {
                    error = Some(format!("{} fields instead of {width}", record.len()));
                    break;
                }
                Ok(true) => {
                    width = record.len();
                    let field = |f: &[u8]| String::from_utf8_lossy(f).into_owned();
                    records.push(record.iter().map(field).collect());
                }
                Ok(false) => break,
                Err(e) => {
                    error = Some(e.to_string());
                    break;
                }
            }
        }
        let next = offset + reader.position().byte() as usize;
        Some(json!({ "records": records, "next": next, "error": error }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_continue_where_the_last_ones_ended() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("a.csv"), "a,b\n\"1\n,\",2\n3\n").expect("write");
        let files = Files::default();
        let opened = files.open(dir.path(), "a.csv");
        let path = opened["path"].as_str().expect("path").to_string();
        let read = |offset| files.records(&path, offset, b',', 2, 1).expect("open");

        let first = read(0);
        assert_eq!(first["records"], json!([["a", "b"]]));
        let second = read(first["next"].as_u64().expect("next") as usize);
        assert_eq!(second["records"], json!([["1\n,", "2"]]));
        let third = read(second["next"].as_u64().expect("next") as usize);
        assert_eq!(third["error"], "1 fields instead of 2");
        assert_eq!(files.read(&path, 13, 99), Some(b"\n".to_vec()));
        assert_eq!(files.read(&path, 99, 1), Some(Vec::new()));

        assert_eq!(files.open(dir.path(), "../")["kind"], "ForbiddenError");
        assert_eq!(files.open(dir.path(), ".")["kind"], "InvalidResourceError");
        assert_eq!(files.open(dir.path(), "nope")["kind"], "NotFoundError");
    }
}
