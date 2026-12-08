use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::data::Schema;

pub type TableId = Uuid;

const METASTORE_FILE: &str = "metastore.json";
const METASTORE_TMP: &str = "metastore.json.tmp";
const TABLES_DIR: &str = "tables";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct Segment {
    pub file: String,
    pub rows: u64,
    #[serde(skip)]
    retired: OnceLock<PathBuf>,
}

impl Segment {
    pub fn new(file: impl Into<String>, rows: u64) -> Self {
        Self {
            file: file.into(),
            rows,
            retired: OnceLock::new(),
        }
    }

    fn retire(&self, path: PathBuf) {
        let _ = self.retired.set(path);
    }
}

impl PartialEq for Segment {
    fn eq(&self, other: &Self) -> bool {
        self.file == other.file && self.rows == other.rows
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        if let Some(path) = self.retired.get() {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableEntry {
    pub id: TableId,
    pub name: String,
    #[serde(rename = "columns")]
    pub schema: Schema,
    pub segments: Arc<[Arc<Segment>]>,
    #[serde(skip)]
    pub files: Arc<tokio::sync::RwLock<()>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredState {
    format_version: u32,
    tables: Vec<TableEntry>,
}

#[derive(Debug, thiserror::Error)]
pub enum MetastoreError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt metastore: {0}")]
    Corrupt(#[from] serde_json::Error),
    #[error("unsupported metastore format version {0}")]
    UnsupportedFormat(u32),
    #[error("table {0} does not exist")]
    TableNotFound(TableId),
    #[error("invalid table definition")]
    InvalidTable(Vec<String>),
    #[error("conflict: {0}")]
    Conflict(String),
}

pub struct Metastore {
    dir: PathBuf,
    tables: HashMap<TableId, Arc<TableEntry>>,
    by_name: HashMap<String, TableId>,
}

impl Metastore {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, MetastoreError> {
        let dir = dir.into();
        fs::create_dir_all(dir.join(TABLES_DIR))?;

        let tables = match fs::read(dir.join(METASTORE_FILE)) {
            Ok(bytes) => {
                let state: StoredState = serde_json::from_slice(&bytes)?;
                if state.format_version != FORMAT_VERSION {
                    return Err(MetastoreError::UnsupportedFormat(state.format_version));
                }
                state.tables
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };

        let tables: HashMap<_, _> = tables.into_iter().map(|t| (t.id, Arc::new(t))).collect();
        let mut ms = Self {
            dir,
            by_name: HashMap::new(),
            tables,
        };
        ms.rebuild_index();
        ms.remove_unreferenced_files()?;
        Ok(ms)
    }

    pub fn tables(&self) -> impl Iterator<Item = &Arc<TableEntry>> {
        self.tables.values()
    }

    pub fn get(&self, id: TableId) -> Option<&Arc<TableEntry>> {
        self.tables.get(&id)
    }

    pub fn get_by_name(&self, name: &str) -> Option<&Arc<TableEntry>> {
        self.by_name.get(name).and_then(|id| self.tables.get(id))
    }

    pub fn data_dir(&self) -> &Path {
        &self.dir
    }

    pub fn table_dir(&self, id: TableId) -> PathBuf {
        self.dir.join(TABLES_DIR).join(id.to_string())
    }

    pub fn create_table(&mut self, name: &str, schema: Schema) -> Result<TableId, MetastoreError> {
        let problems = self.validate_new_table(name, &schema);
        if !problems.is_empty() {
            return Err(MetastoreError::InvalidTable(problems));
        }
        let entry = TableEntry {
            id: Uuid::new_v4(),
            name: name.to_owned(),
            schema,
            segments: Arc::from([]),
            files: Arc::default(),
        };
        let id = entry.id;
        self.apply(|tables| {
            tables.insert(id, Arc::new(entry));
            Ok(())
        })?;
        Ok(id)
    }

    pub fn drop_table(&mut self, id: TableId) -> Result<Arc<TableEntry>, MetastoreError> {
        self.apply(|tables| tables.remove(&id).ok_or(MetastoreError::TableNotFound(id)))
    }

    pub fn commit_segment(&mut self, id: TableId, segment: Segment) -> Result<(), MetastoreError> {
        self.apply(|tables| {
            let old = tables.get(&id).ok_or(MetastoreError::TableNotFound(id))?;
            let mut segments = old.segments.to_vec();
            segments.push(Arc::new(segment));
            let new = TableEntry {
                segments: segments.into(),
                ..TableEntry::clone(old)
            };
            tables.insert(id, Arc::new(new));
            Ok(())
        })
    }

    pub fn replace_segments(
        &mut self,
        id: TableId,
        old: &[Arc<Segment>],
        merged: Segment,
    ) -> Result<(), MetastoreError> {
        let mut merged = Some(Arc::new(merged));
        self.apply(|tables| {
            let table = tables.get(&id).ok_or(MetastoreError::TableNotFound(id))?;
            let is_old = |s: &Arc<Segment>| old.iter().any(|o| Arc::ptr_eq(o, s));
            if table.segments.iter().filter(|s| is_old(s)).count() != old.len() {
                return Err(MetastoreError::Conflict(
                    "segments to replace are no longer in the table".into(),
                ));
            }
            let mut segments = Vec::with_capacity(table.segments.len() + 1 - old.len());
            for s in table.segments.iter() {
                if !is_old(s) {
                    segments.push(s.clone());
                } else if let Some(m) = merged.take() {
                    segments.push(m);
                }
            }
            let new = TableEntry {
                segments: segments.into(),
                ..TableEntry::clone(table)
            };
            tables.insert(id, Arc::new(new));
            Ok(())
        })?;
        let dir = self.table_dir(id);
        for s in old {
            s.retire(dir.join(&s.file));
        }
        Ok(())
    }

    fn validate_new_table(&self, name: &str, schema: &Schema) -> Vec<String> {
        let mut problems = Vec::new();
        if name.is_empty() {
            problems.push("table name must not be empty".to_owned());
        } else if self.by_name.contains_key(name) {
            problems.push(format!("table {name:?} already exists"));
        }
        if schema.is_empty() {
            problems.push("table must have at least one column".to_owned());
        }
        let mut seen = std::collections::HashSet::new();
        for f in schema.fields() {
            if f.name.is_empty() {
                problems.push("column name must not be empty".to_owned());
            } else if !seen.insert(f.name.as_str()) {
                problems.push(format!("duplicate column name {:?}", f.name));
            }
        }
        problems
    }

    fn apply<T>(
        &mut self,
        change: impl FnOnce(&mut HashMap<TableId, Arc<TableEntry>>) -> Result<T, MetastoreError>,
    ) -> Result<T, MetastoreError> {
        let mut next = self.tables.clone();
        let out = change(&mut next)?;
        self.persist(&next)?;
        self.tables = next;
        self.rebuild_index();
        Ok(out)
    }

    fn persist(&self, tables: &HashMap<TableId, Arc<TableEntry>>) -> Result<(), MetastoreError> {
        let mut sorted: Vec<&TableEntry> = tables.values().map(|t| t.as_ref()).collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        #[derive(Serialize)]
        struct Out<'a> {
            format_version: u32,
            tables: Vec<&'a TableEntry>,
        }
        let bytes = serde_json::to_vec_pretty(&Out {
            format_version: FORMAT_VERSION,
            tables: sorted,
        })?;
        write_atomic(&self.dir, METASTORE_FILE, METASTORE_TMP, &bytes)?;
        Ok(())
    }

    fn rebuild_index(&mut self) {
        self.by_name = self.tables.values().map(|t| (t.name.clone(), t.id)).collect();
    }

    fn remove_unreferenced_files(&self) -> Result<(), MetastoreError> {
        remove_if_exists(&self.dir.join(METASTORE_TMP))?;
        for entry in fs::read_dir(self.dir.join(TABLES_DIR))? {
            let entry = entry?;
            let path = entry.path();
            let table = entry
                .file_name()
                .to_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .and_then(|id| self.tables.get(&id))
                .filter(|_| path.is_dir());
            let Some(table) = table else {
                remove_any(&path)?;
                continue;
            };
            for file in fs::read_dir(&path)? {
                let file = file?;
                let keep = file
                    .file_name()
                    .to_str()
                    .is_some_and(|n| table.segments.iter().any(|s| s.file == n));
                if !keep {
                    remove_any(&file.path())?;
                }
            }
        }
        Ok(())
    }
}

pub fn write_atomic(dir: &Path, name: &str, tmp: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp_path = dir.join(tmp);
    let mut f = File::create(&tmp_path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp_path, dir.join(name))?;
    sync_dir(dir)
}

pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{ColumnType, Field};

    fn people() -> Schema {
        Schema::new(vec![
            Field::new("id", ColumnType::Int64),
            Field::new("name", ColumnType::Varchar),
        ])
    }

    fn seg(file: &str, rows: u64) -> Segment {
        Segment::new(file, rows)
    }

    fn touch(ms: &Metastore, id: TableId, file: &str) {
        let dir = ms.table_dir(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(file), b"x").unwrap();
    }

    #[test]
    fn create_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let mut ms = Metastore::open(dir.path()).unwrap();
            ms.create_table("people", people()).unwrap()
        };
        let ms = Metastore::open(dir.path()).unwrap();
        let t = ms.get(id).unwrap();
        assert_eq!(t.name, "people");
        assert_eq!(t.schema, people());
        assert!(t.segments.is_empty());
        assert_eq!(ms.get_by_name("people").unwrap().id, id);
    }

    #[test]
    fn json_layout() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        ms.create_table("people", people()).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(METASTORE_FILE)).unwrap()).unwrap();
        assert_eq!(v["format_version"], 1);
        assert_eq!(v["tables"][0]["columns"][1]["type"], "VARCHAR");
    }

    #[test]
    fn validation_collects_all_problems() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        ms.create_table("people", people()).unwrap();

        let dup_cols = Schema::new(vec![
            Field::new("a", ColumnType::Int64),
            Field::new("a", ColumnType::Varchar),
            Field::new("", ColumnType::Int64),
        ]);
        match ms.create_table("people", dup_cols) {
            Err(MetastoreError::InvalidTable(p)) => assert_eq!(p.len(), 3, "{p:?}"),
            other => panic!("unexpected {other:?}"),
        }
        match ms.create_table("", Schema::new(vec![])) {
            Err(MetastoreError::InvalidTable(p)) => assert_eq!(p.len(), 2, "{p:?}"),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(ms.tables().count(), 1);
    }

    #[test]
    fn drop_then_recreate_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        let id1 = ms.create_table("people", people()).unwrap();
        ms.drop_table(id1).unwrap();
        assert!(ms.get(id1).is_none());
        assert!(ms.get_by_name("people").is_none());
        assert!(matches!(
            ms.drop_table(id1),
            Err(MetastoreError::TableNotFound(_))
        ));
        let id2 = ms.create_table("people", people()).unwrap();
        assert_ne!(id1, id2);
    }

    #[test]
    fn commit_appends_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        let id = ms.create_table("people", people()).unwrap();
        touch(&ms, id, "s1.isbd");
        touch(&ms, id, "s2.isbd");
        ms.commit_segment(id, seg("s1.isbd", 5)).unwrap();
        ms.commit_segment(id, seg("s2.isbd", 7)).unwrap();
        drop(ms);

        let ms = Metastore::open(dir.path()).unwrap();
        let segs = &ms.get(id).unwrap().segments;
        let segs: Vec<&Segment> = segs.iter().map(|s| s.as_ref()).collect();
        assert_eq!(segs, vec![&seg("s1.isbd", 5), &seg("s2.isbd", 7)]);
        assert!(ms.table_dir(id).join("s2.isbd").exists());
    }

    #[test]
    fn snapshot_is_unaffected_by_later_commit() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        let id = ms.create_table("people", people()).unwrap();
        ms.commit_segment(id, seg("s1.isbd", 1)).unwrap();

        let snap = ms.get(id).unwrap().segments.clone();
        ms.commit_segment(id, seg("s2.isbd", 1)).unwrap();

        assert_eq!(snap.len(), 1);
        assert_eq!(ms.get(id).unwrap().segments.len(), 2);
    }

    #[test]
    fn commit_after_drop_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        let id = ms.create_table("people", people()).unwrap();
        ms.drop_table(id).unwrap();
        let id2 = ms.create_table("people", people()).unwrap();
        assert!(matches!(
            ms.commit_segment(id, seg("s1.isbd", 1)),
            Err(MetastoreError::TableNotFound(_))
        ));
        assert!(ms.get(id2).unwrap().segments.is_empty());
    }

    #[test]
    fn open_removes_unreferenced_files() {
        let dir = tempfile::tempdir().unwrap();
        let (kept, dropped) = {
            let mut ms = Metastore::open(dir.path()).unwrap();
            let kept = ms.create_table("a", people()).unwrap();
            let dropped = ms.create_table("b", people()).unwrap();
            touch(&ms, kept, "s1.isbd");
            ms.commit_segment(kept, seg("s1.isbd", 1)).unwrap();
            touch(&ms, kept, "s2.isbd.tmp");
            touch(&ms, kept, "s3.isbd");
            touch(&ms, dropped, "s1.isbd");
            ms.commit_segment(dropped, seg("s1.isbd", 1)).unwrap();
            ms.drop_table(dropped).unwrap();
            fs::write(dir.path().join(METASTORE_TMP), b"garbage").unwrap();
            fs::write(dir.path().join(TABLES_DIR).join("junk"), b"x").unwrap();
            (kept, dropped)
        };
        let shadowed = {
            let mut ms = Metastore::open(dir.path()).unwrap();
            let id = ms.create_table("c", people()).unwrap();
            fs::write(ms.table_dir(id), b"not a directory").unwrap();
            id
        };

        let ms = Metastore::open(dir.path()).unwrap();
        let mut left: Vec<_> = fs::read_dir(ms.table_dir(kept))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, vec!["s1.isbd"]);
        assert!(!ms.table_dir(dropped).exists());
        assert!(!dir.path().join(METASTORE_TMP).exists());
        assert!(!dir.path().join(TABLES_DIR).join("junk").exists());
        assert!(!ms.table_dir(shadowed).exists());
    }

    #[test]
    fn rejects_unknown_format_version() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(METASTORE_FILE),
            br#"{"format_version": 99, "tables": []}"#,
        )
        .unwrap();
        assert!(matches!(
            Metastore::open(dir.path()),
            Err(MetastoreError::UnsupportedFormat(99))
        ));
    }

    #[test]
    fn rejects_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(METASTORE_FILE), b"{not json").unwrap();
        assert!(matches!(
            Metastore::open(dir.path()),
            Err(MetastoreError::Corrupt(_))
        ));
    }

    #[test]
    fn replace_segments_swaps_and_retires_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        let id = ms.create_table("people", people()).unwrap();
        for f in ["a.isbd", "b.isbd", "c.isbd", "m.isbd"] {
            touch(&ms, id, f);
        }
        for f in ["a.isbd", "b.isbd", "c.isbd"] {
            ms.commit_segment(id, seg(f, 1)).unwrap();
        }
        let snapshot = ms.get(id).unwrap().segments.clone();
        let old = vec![snapshot[0].clone(), snapshot[1].clone()];
        ms.replace_segments(id, &old, seg("m.isbd", 2)).unwrap();
        drop(old);

        let files: Vec<_> = ms.get(id).unwrap().segments.iter().map(|s| s.file.clone()).collect();
        assert_eq!(files, vec!["m.isbd", "c.isbd"]);
        let dir_a = ms.table_dir(id).join("a.isbd");
        assert!(dir_a.exists(), "deleted while a snapshot still holds it");
        drop(snapshot);
        assert!(!dir_a.exists());
        assert!(!ms.table_dir(id).join("b.isbd").exists());
        assert!(ms.table_dir(id).join("c.isbd").exists());

        drop(ms);
        let ms = Metastore::open(dir.path()).unwrap();
        assert_eq!(ms.get(id).unwrap().segments.len(), 2);
    }

    #[test]
    fn replace_segments_conflicts_leave_state_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        let id = ms.create_table("people", people()).unwrap();
        touch(&ms, id, "a.isbd");
        ms.commit_segment(id, seg("a.isbd", 1)).unwrap();
        let old = ms.get(id).unwrap().segments.to_vec();
        ms.replace_segments(id, &old, seg("m1.isbd", 1)).unwrap();

        assert!(matches!(
            ms.replace_segments(id, &old, seg("m2.isbd", 1)),
            Err(MetastoreError::Conflict(_))
        ));
        let files: Vec<_> = ms.get(id).unwrap().segments.iter().map(|s| s.file.clone()).collect();
        assert_eq!(files, vec!["m1.isbd"]);

        ms.drop_table(id).unwrap();
        assert!(matches!(
            ms.replace_segments(id, &[], seg("m3.isbd", 1)),
            Err(MetastoreError::TableNotFound(_))
        ));
    }

    #[test]
    fn live_segments_are_not_deleted_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let mut ms = Metastore::open(dir.path()).unwrap();
            let id = ms.create_table("people", people()).unwrap();
            touch(&ms, id, "a.isbd");
            ms.commit_segment(id, seg("a.isbd", 1)).unwrap();
            id
        };
        let ms = Metastore::open(dir.path()).unwrap();
        assert!(ms.table_dir(id).join("a.isbd").exists());
    }
}
