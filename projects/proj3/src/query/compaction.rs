use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::{self, Thread};

use tokio::sync::OwnedRwLockReadGuard;
use uuid::Uuid;

use super::Engine;
use crate::data::{Column, RecordBatch, Schema};
use crate::file::{FileError, FileReader, FileWriter};
use crate::metastore::{sync_dir, Metastore, MetastoreError, Segment, TableId};

const MERGE_BATCH_ROWS: usize = 64 * 1024;
const MERGE_BATCH_BYTES: usize = 256 * 1024;

pub struct Compactor {
    factor: u64,
    dirty: AtomicBool,
    shutdown: AtomicBool,
    thread: OnceLock<Thread>,
}

impl Compactor {
    pub fn start(factor: u64, engine: Weak<Engine>) -> Arc<Self> {
        assert!(factor >= 2, "compaction factor must be at least 2");
        let compactor = Arc::new(Self {
            factor,
            dirty: AtomicBool::new(true),
            shutdown: AtomicBool::new(false),
            thread: OnceLock::new(),
        });
        let worker = compactor.clone();
        thread::Builder::new()
            .name("compactor".into())
            .spawn(move || worker.run(engine))
            .expect("cannot spawn compactor thread");
        compactor
    }

    pub fn notify(&self) {
        self.dirty.store(true, SeqCst);
        if let Some(t) = self.thread.get() {
            t.unpark();
        }
    }

    pub fn stop(&self) {
        self.shutdown.store(true, SeqCst);
        if let Some(t) = self.thread.get() {
            t.unpark();
        }
    }

    fn run(&self, engine: Weak<Engine>) {
        let _ = self.thread.set(thread::current());
        loop {
            if self.shutdown.load(SeqCst) {
                return;
            }
            if self.dirty.swap(false, SeqCst) {
                let Some(engine) = engine.upgrade() else {
                    return;
                };
                while let Some(job) = next_job(&engine.metastore, self.factor) {
                    if let Err(e) = merge(&engine.metastore, job) {
                        eprintln!("compaction failed: {e}");
                        break;
                    }
                }
                continue;
            }
            thread::park();
        }
    }
}

pub fn pick(rows: &[u64], factor: u64) -> Option<Vec<usize>> {
    let mut tiers: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, &r) in rows.iter().enumerate() {
        tiers.entry(r.max(1).ilog(factor)).or_default().push(i);
    }
    tiers
        .into_values()
        .find(|members| members.len() as u64 >= factor)
        .map(|mut members| {
            members.truncate(factor as usize);
            members
        })
}

struct Job {
    table_id: TableId,
    table_dir: PathBuf,
    schema: Schema,
    inputs: Vec<Arc<Segment>>,
    _files: OwnedRwLockReadGuard<()>,
}

fn next_job(metastore: &Mutex<Metastore>, factor: u64) -> Option<Job> {
    let ms = metastore.lock().unwrap();
    let mut tables: Vec<_> = ms.tables().collect();
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    tables.into_iter().find_map(|t| {
        let rows: Vec<u64> = t.segments.iter().map(|s| s.rows).collect();
        let picked = pick(&rows, factor)?;
        let files = t.files.clone().try_read_owned().ok()?;
        Some(Job {
            table_id: t.id,
            table_dir: ms.table_dir(t.id),
            schema: t.schema.clone(),
            inputs: picked.into_iter().map(|i| t.segments[i].clone()).collect(),
            _files: files,
        })
    })
}

#[derive(Debug, thiserror::Error)]
enum MergeError {
    #[error(transparent)]
    File(#[from] FileError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Metastore(#[from] MetastoreError),
}

fn merge(metastore: &Mutex<Metastore>, job: Job) -> Result<(), MergeError> {
    let file = format!("seg-{}.isbd", Uuid::new_v4());
    let tmp = job.table_dir.join(format!("{file}.tmp"));
    let path = job.table_dir.join(&file);

    let rows = match write_merged(&job, &tmp) {
        Ok(rows) => rows,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    fs::rename(&tmp, &path)?;
    sync_dir(&job.table_dir)?;

    let committed = metastore
        .lock()
        .unwrap()
        .replace_segments(job.table_id, &job.inputs, Segment::new(file, rows));
    if let Err(e) = committed {
        let _ = fs::remove_file(&path);
        if matches!(e, MetastoreError::TableNotFound(_) | MetastoreError::Conflict(_)) {
            return Ok(());
        }
        return Err(e.into());
    }
    Ok(())
}

fn write_merged(job: &Job, tmp: &Path) -> Result<u64, MergeError> {
    let mut writer = FileWriter::create(tmp, &job.schema)?;
    let mut pending = RecordBatch::new(&job.schema);
    let mut rows = 0u64;
    for segment in &job.inputs {
        let reader = FileReader::open(job.table_dir.join(&segment.file))?;
        let proj = reader.full_projection();
        let mut batch = reader.new_batch(&proj);
        for group in 0..reader.num_row_groups() {
            reader.read_row_group(group, &proj, &mut batch)?;
            pending.append(&batch);
            rows += batch.num_rows() as u64;
            if pending.num_rows() >= MERGE_BATCH_ROWS || approx_bytes(&pending) >= MERGE_BATCH_BYTES {
                writer.write_batch(&pending)?;
                pending.clear();
            }
        }
    }
    writer.write_batch(&pending)?;
    writer.finish()?;
    Ok(rows)
}

fn approx_bytes(batch: &RecordBatch) -> usize {
    batch
        .columns()
        .iter()
        .map(|c| match c {
            Column::Int64(v) => v.len() * 8,
            Column::Varchar(v) => v.data.len() + v.len() * 4,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::pick;

    #[test]
    fn picks_lowest_full_tier() {
        assert_eq!(pick(&[5, 5, 5], 4), None);
        assert_eq!(pick(&[5, 5, 5, 5], 4), Some(vec![0, 1, 2, 3]));
        assert_eq!(pick(&[20, 5, 5, 5, 5, 20], 4), Some(vec![1, 2, 3, 4]));
        assert_eq!(pick(&[1, 2, 1], 2), Some(vec![0, 2]));
    }

    #[test]
    fn tiers_are_powers_of_the_factor() {
        assert_eq!(pick(&[4, 15], 4), None);
        assert_eq!(pick(&[4, 15, 8, 3], 4), None);
        assert_eq!(pick(&[4, 15, 8, 3, 12], 4), Some(vec![0, 1, 2, 4]));
        assert_eq!(pick(&[0, 1, 3], 4), None);
    }

    #[test]
    fn binary_counter_with_factor_two() {
        let mut segments: Vec<u64> = Vec::new();
        for n in 1..=16u64 {
            segments.push(1);
            while let Some(picked) = pick(&segments, 2) {
                let merged: u64 = picked.iter().map(|&i| segments[i]).sum();
                for &i in picked.iter().rev() {
                    segments.remove(i);
                }
                segments.push(merged);
            }
            assert_eq!(segments.len() as u32, n.count_ones(), "after {n} copies: {segments:?}");
        }
    }
}
