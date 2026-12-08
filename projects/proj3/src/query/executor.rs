use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;

use uuid::Uuid;

use super::planner::{CopyPlan, Plan, ScanPlan};
use super::result::ResultFile;
use super::Problem;
use crate::csv_import::{CsvBatchReader, CsvError, CsvOptions};
use crate::data::RecordBatch;
use crate::file::{FileReader, FileWriter};
use crate::metastore::{sync_dir, Metastore, MetastoreError, Segment};

pub type Output = Option<ResultFile>;

const COPY_BATCH_ROWS: usize = 64 * 1024;
const COPY_BATCH_BYTES: usize = 256 * 1024;

pub fn execute(
    plan: Plan,
    metastore: &Mutex<Metastore>,
    result_path: &Path,
) -> Result<Output, Vec<Problem>> {
    match plan {
        Plan::Copy(p) => copy(&p, metastore).map(|()| None).map_err(|p| vec![p]),
        Plan::Scan(p) => scan(&p, result_path).map(Some).map_err(|p| vec![p]),
    }
}

fn copy(plan: &CopyPlan, metastore: &Mutex<Metastore>) -> Result<(), Problem> {
    fs::create_dir_all(&plan.table_dir).map_err(internal)?;
    let file = format!("seg-{}.isbd", Uuid::new_v4());
    let tmp = plan.table_dir.join(format!("{file}.tmp"));
    let path = plan.table_dir.join(&file);

    let rows = match write_segment(plan, &tmp) {
        Ok(rows) => rows,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if rows == 0 {
        let _ = fs::remove_file(&tmp);
        return Ok(());
    }
    fs::rename(&tmp, &path).map_err(internal)?;
    sync_dir(&plan.table_dir).map_err(internal)?;

    let committed = metastore
        .lock()
        .unwrap()
        .commit_segment(plan.table_id, Segment::new(file, rows));
    committed.map_err(|e| {
        let _ = fs::remove_file(&path);
        match e {
            MetastoreError::TableNotFound(_) => {
                Problem::new("destination table was deleted while COPY was running")
            }
            other => internal(other),
        }
    })
}

fn write_segment(plan: &CopyPlan, tmp: &Path) -> Result<u64, Problem> {
    let opts = CsvOptions {
        has_header: plan.has_header,
        max_rows: COPY_BATCH_ROWS,
        max_bytes: COPY_BATCH_BYTES,
        ..CsvOptions::default()
    };
    let mut reader = if plan.explicit_mapping {
        CsvBatchReader::open_mapped(&plan.source, &plan.schema, opts, plan.mapping.clone())
    } else {
        CsvBatchReader::open(&plan.source, &plan.schema, opts)
    }
    .map_err(|e| csv_problem(e, &plan.source))?;

    let mut writer = FileWriter::create(tmp, &plan.schema).map_err(internal)?;
    let mut batch = RecordBatch::new(&plan.schema);
    let mut rows = 0u64;
    while reader
        .next_batch(&mut batch)
        .map_err(|e| csv_problem(e, &plan.source))?
    {
        writer.write_batch(&batch).map_err(internal)?;
        rows += batch.num_rows() as u64;
    }
    writer.finish().map_err(internal)?;
    Ok(rows)
}

fn scan(plan: &ScanPlan, result_path: &Path) -> Result<ResultFile, Problem> {
    let mut result = ResultFile {
        path: result_path.to_owned(),
        rows: 0,
    };
    let mut out = FileWriter::create(&result.path, &plan.schema).map_err(internal)?;
    for segment in plan.segments.iter() {
        let path = plan.table_dir.join(&segment.file);
        let reader = FileReader::open(&path).map_err(|e| segment_problem(e, &path))?;
        if reader.schema() != &plan.schema {
            return Err(segment_problem("schema does not match table", &path));
        }
        let proj = reader.full_projection();
        let mut batch = reader.new_batch(&proj);
        for group in 0..reader.num_row_groups() {
            reader
                .read_row_group(group, &proj, &mut batch)
                .map_err(|e| segment_problem(e, &path))?;
            out.write_batch(&batch).map_err(internal)?;
            result.rows += batch.num_rows() as u64;
        }
    }
    out.finish_unsynced().map_err(internal)?;
    Ok(result)
}

fn segment_problem(e: impl std::fmt::Display, path: &Path) -> Problem {
    Problem::with_context(format!("cannot read segment: {e}"), path.display().to_string())
}

fn csv_problem(e: CsvError, source: &Path) -> Problem {
    let context = source.display().to_string();
    match e {
        CsvError::Io(io) if io.kind() == ErrorKind::NotFound => {
            Problem::with_context("source file does not exist", context)
        }
        CsvError::Io(io) => Problem::with_context(format!("cannot read source file: {io}"), context),
        other => Problem::with_context(format!("invalid CSV data: {other}"), context),
    }
}

fn internal(e: impl std::fmt::Display) -> Problem {
    Problem::new(format!("internal error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Column, ColumnType, Field, Schema};
    use crate::file::FileReader;
    use crate::query::definition::{CopyQuery, QueryDefinition};
    use crate::query::planner;

    struct Setup {
        dir: tempfile::TempDir,
        metastore: Mutex<Metastore>,
    }

    impl Setup {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut ms = Metastore::open(dir.path().join("db")).unwrap();
            ms.create_table(
                "people",
                Schema::new(vec![
                    Field::new("id", ColumnType::Int64),
                    Field::new("name", ColumnType::Varchar),
                ]),
            )
            .unwrap();
            Self {
                dir,
                metastore: Mutex::new(ms),
            }
        }

        fn csv(&self, content: &str) -> String {
            let path = self.dir.path().join(format!("{}.csv", Uuid::new_v4()));
            fs::write(&path, content).unwrap();
            path.to_str().unwrap().to_owned()
        }

        fn plan(&self, source: &str, header: bool, columns: Option<&[&str]>) -> Plan {
            let def = QueryDefinition::Copy(CopyQuery {
                source_filepath: source.into(),
                destination_table_name: "people".into(),
                destination_columns: columns.map(|c| c.iter().map(|s| s.to_string()).collect()),
                does_csv_contain_header: Some(header),
            });
            planner::plan(&def, &self.metastore.lock().unwrap()).unwrap()
        }

        fn segments(&self) -> Vec<std::sync::Arc<Segment>> {
            let ms = self.metastore.lock().unwrap();
            ms.get_by_name("people").unwrap().segments.to_vec()
        }

        fn table_files(&self) -> Vec<String> {
            let ms = self.metastore.lock().unwrap();
            let dir = ms.table_dir(ms.get_by_name("people").unwrap().id);
            match fs::read_dir(dir) {
                Ok(entries) => entries
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect(),
                Err(_) => Vec::new(),
            }
        }

        fn read_all(&self) -> (Vec<i64>, Vec<String>) {
            let ms = self.metastore.lock().unwrap();
            let t = ms.get_by_name("people").unwrap();
            let (mut ids, mut names) = (Vec::new(), Vec::new());
            for seg in t.segments.iter() {
                let r = FileReader::open(ms.table_dir(t.id).join(&seg.file)).unwrap();
                let proj = r.full_projection();
                let mut b = r.new_batch(&proj);
                for g in 0..r.num_row_groups() {
                    r.read_row_group(g, &proj, &mut b).unwrap();
                    let (Column::Int64(i), Column::Varchar(n)) = (b.column(0), b.column(1)) else {
                        panic!("unexpected column types");
                    };
                    ids.extend(i);
                    names.extend(n.iter().map(|s| String::from_utf8(s.to_vec()).unwrap()));
                }
            }
            (ids, names)
        }
    }

    fn run(s: &Setup, plan: Plan) -> Result<Output, Vec<Problem>> {
        execute(plan, &s.metastore, &s.dir.path().join("result.isbd"))
    }

    #[test]
    fn copy_writes_and_commits_one_segment() {
        let s = Setup::new();
        let src = s.csv("id,name\n1,Jan\n2,Ilona");
        assert!(run(&s, s.plan(&src, true, None)).unwrap().is_none());

        let segs = s.segments();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].rows, 2);
        assert_eq!(s.table_files(), vec![segs[0].file.clone()]);
        assert_eq!(s.read_all(), (vec![1, 2], vec!["Jan".into(), "Ilona".into()]));
    }

    #[test]
    fn copy_with_mapping_and_extra_fields() {
        let s = Setup::new();
        let src = s.csv("Jan,1,ignored\nIlona,2,ignored\n");
        run(&s, s.plan(&src, false, Some(&["name", "id"])))
            .unwrap();
        assert_eq!(s.read_all(), (vec![1, 2], vec!["Jan".into(), "Ilona".into()]));
    }

    #[test]
    fn repeated_copies_accumulate() {
        let s = Setup::new();
        let src = s.csv("1,a\n2,b\n");
        for _ in 0..3 {
            run(&s, s.plan(&src, false, None))
            .unwrap();
        }
        assert_eq!(s.segments().len(), 3);
        assert_eq!(s.read_all().0, vec![1, 2, 1, 2, 1, 2]);
    }

    #[test]
    fn failures_leave_no_files_and_no_segments() {
        let s = Setup::new();
        let good = s.csv("1,a\n");
        run(&s, s.plan(&good, false, None))
            .unwrap();

        let cases = [
            "/nonexistent/path/data.csv".to_owned(),
            s.csv("1,a\nnot_a_number,b\n"),
            s.csv("1,a\n2\n"),
        ];
        for src in &cases {
            let err = run(&s, s.plan(src, false, None))
            .unwrap_err();
            assert_eq!(err[0].context.as_deref(), Some(src.as_str()), "{err:?}");
        }
        assert_eq!(s.segments().len(), 1);
        assert_eq!(s.table_files().len(), 1);
    }

    #[test]
    fn empty_csv_commits_nothing() {
        let s = Setup::new();
        let src = s.csv("id,name\n");
        run(&s, s.plan(&src, true, None))
            .unwrap();
        assert!(s.segments().is_empty());
        assert!(s.table_files().is_empty());
    }

    #[test]
    fn copy_into_table_dropped_after_planning_fails_cleanly() {
        let s = Setup::new();
        let src = s.csv("1,a\n");
        let plan = s.plan(&src, false, None);
        let id = s.metastore.lock().unwrap().get_by_name("people").unwrap().id;
        s.metastore.lock().unwrap().drop_table(id).unwrap();

        let Plan::Copy(ref p) = plan else { unreachable!() };
        let table_dir = p.table_dir.clone();
        let err = run(&s, plan).unwrap_err();
        assert!(err[0].error.contains("deleted"), "{err:?}");
        assert_eq!(fs::read_dir(&table_dir).unwrap().count(), 0);
    }
}
