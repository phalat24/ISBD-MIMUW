use std::fs;
use std::io::Write;
use std::path::PathBuf;

use crate::data::Column;
use crate::file::{FileError, FileReader};

const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub struct ResultFile {
    pub path: PathBuf,
    pub rows: u64,
}

impl Drop for ResultFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error(transparent)]
    File(#[from] FileError),
    #[error("client disconnected")]
    Disconnected,
}

pub fn write_json(
    file: &ResultFile,
    row_limit: Option<u64>,
    mut emit: impl FnMut(Vec<u8>) -> bool,
) -> Result<(), StreamError> {
    let reader = FileReader::open(&file.path)?;
    let rows = row_limit.map_or(file.rows, |l| l.min(file.rows));
    let mut out = Vec::with_capacity(CHUNK_BYTES + 1024);
    let mut flush = |out: &mut Vec<u8>, force: bool| {
        if out.len() >= CHUNK_BYTES || (force && !out.is_empty()) {
            let chunk = std::mem::replace(out, Vec::with_capacity(CHUNK_BYTES + 1024));
            if !emit(chunk) {
                return Err(StreamError::Disconnected);
            }
        }
        Ok(())
    };

    write!(out, r#"[{{"rowCount":{rows},"columns":["#).unwrap();
    for col in 0..reader.schema().len() {
        if col > 0 {
            out.push(b',');
        }
        out.push(b'[');
        let proj = reader.projection(&[col])?;
        let mut batch = reader.new_batch(&proj);
        let mut remaining = rows as usize;
        let mut first = true;
        for group in 0..reader.num_row_groups() {
            if remaining == 0 {
                break;
            }
            reader.read_row_group(group, &proj, &mut batch)?;
            let n = batch.num_rows().min(remaining);
            remaining -= n;
            for i in 0..n {
                if !first {
                    out.push(b',');
                }
                first = false;
                match batch.column(0) {
                    Column::Int64(v) => write!(out, "{}", v[i]).unwrap(),
                    Column::Varchar(v) => {
                        let s = String::from_utf8_lossy(v.get(i));
                        serde_json::to_writer(&mut out, s.as_ref()).unwrap();
                    }
                }
                flush(&mut out, false)?;
            }
        }
        out.push(b']');
    }
    out.extend_from_slice(b"]}]");
    flush(&mut out, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{ColumnType, Field, RecordBatch, Schema, VarcharColumn};
    use crate::file::FileWriter;
    use serde_json::{json, Value};

    fn result_file(dir: &tempfile::TempDir, batches: &[(Vec<i64>, Vec<&str>)]) -> ResultFile {
        let schema = Schema::new(vec![
            Field::new("id", ColumnType::Int64),
            Field::new("s", ColumnType::Varchar),
        ]);
        let path = dir.path().join("r.isbd");
        let mut w = FileWriter::create(&path, &schema).unwrap();
        let mut rows = 0;
        for (ints, strs) in batches {
            let mut v = VarcharColumn::new();
            strs.iter().for_each(|s| v.push(s.as_bytes()));
            rows += ints.len() as u64;
            w.write_batch(&RecordBatch::from_columns(vec![
                Column::Int64(ints.clone()),
                Column::Varchar(v),
            ]))
            .unwrap();
        }
        w.finish_unsynced().unwrap();
        ResultFile { path, rows }
    }

    fn render(file: &ResultFile, limit: Option<u64>) -> (Value, usize) {
        let mut bytes = Vec::new();
        let mut chunks = 0;
        write_json(file, limit, |c| {
            chunks += 1;
            bytes.extend(c);
            true
        })
        .unwrap();
        (serde_json::from_slice(&bytes).unwrap(), chunks)
    }

    #[test]
    fn columns_span_row_groups() {
        let dir = tempfile::tempdir().unwrap();
        let f = result_file(&dir, &[(vec![1, 2], vec!["a", "b\"q"]), (vec![3], vec!["ż"])]);
        let (v, _) = render(&f, None);
        assert_eq!(v, json!([{"rowCount": 3, "columns": [[1, 2, 3], ["a", "b\"q", "ż"]]}]));
    }

    #[test]
    fn row_limit_cuts_every_column() {
        let dir = tempfile::tempdir().unwrap();
        let f = result_file(&dir, &[(vec![1, 2], vec!["a", "b"]), (vec![3], vec!["c"])]);
        assert_eq!(
            render(&f, Some(2)).0,
            json!([{"rowCount": 2, "columns": [[1, 2], ["a", "b"]]}])
        );
        assert_eq!(
            render(&f, Some(0)).0,
            json!([{"rowCount": 0, "columns": [[], []]}])
        );
        assert_eq!(render(&f, Some(99)).0[0]["rowCount"], 3);
    }

    #[test]
    fn empty_result_has_exact_empty_arrays() {
        let dir = tempfile::tempdir().unwrap();
        let f = result_file(&dir, &[]);
        let mut bytes = Vec::new();
        write_json(&f, None, |c| {
            bytes.extend(c);
            true
        })
        .unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), r#"[{"rowCount":0,"columns":[[],[]]}]"#);
    }

    #[test]
    fn large_results_are_chunked_and_stop_on_disconnect() {
        let dir = tempfile::tempdir().unwrap();
        let ints: Vec<i64> = (0..100_000).collect();
        let strs = vec!["value"; 100_000];
        let f = result_file(&dir, &[(ints, strs)]);
        let (v, chunks) = render(&f, None);
        assert_eq!(v[0]["columns"][0].as_array().unwrap().len(), 100_000);
        assert!(chunks > 5, "{chunks}");

        let mut calls = 0;
        let r = write_json(&f, None, |_| {
            calls += 1;
            false
        });
        assert!(matches!(r, Err(StreamError::Disconnected)));
        assert_eq!(calls, 1);
    }

    #[test]
    fn drop_removes_file() {
        let dir = tempfile::tempdir().unwrap();
        let f = result_file(&dir, &[(vec![1], vec!["a"])]);
        let path = f.path.clone();
        assert!(path.exists());
        drop(f);
        assert!(!path.exists());
    }
}
