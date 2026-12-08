use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::OwnedRwLockReadGuard;

use super::definition::{CopyQuery, QueryDefinition, SelectQuery};
use super::Problem;
use crate::data::Schema;
use crate::metastore::{Metastore, Segment, TableEntry, TableId};

#[derive(Debug)]
pub enum Plan {
    Copy(CopyPlan),
    Scan(ScanPlan),
}

#[derive(Debug)]
pub struct CopyPlan {
    pub source: PathBuf,
    pub has_header: bool,
    pub table_id: TableId,
    pub table_dir: PathBuf,
    pub schema: Schema,
    pub mapping: Vec<usize>,
    pub explicit_mapping: bool,
    pub files: OwnedRwLockReadGuard<()>,
}

#[derive(Debug)]
pub struct ScanPlan {
    pub schema: Schema,
    pub table_dir: PathBuf,
    pub segments: Arc<[Arc<Segment>]>,
    pub files: OwnedRwLockReadGuard<()>,
}

pub fn plan(definition: &QueryDefinition, metastore: &Metastore) -> Result<Plan, Vec<Problem>> {
    match definition {
        QueryDefinition::Copy(q) => plan_copy(q, metastore).map(Plan::Copy),
        QueryDefinition::Select(q) => plan_select(q, metastore).map(Plan::Scan),
    }
}

fn plan_copy(q: &CopyQuery, metastore: &Metastore) -> Result<CopyPlan, Vec<Problem>> {
    let table = metastore
        .get_by_name(&q.destination_table_name)
        .ok_or_else(|| vec![table_not_found(&q.destination_table_name)])?;
    let mapping = match &q.destination_columns {
        None => (0..table.schema.len()).collect(),
        Some(columns) => column_mapping(&table.schema, columns)?,
    };
    Ok(CopyPlan {
        source: PathBuf::from(&q.source_filepath),
        has_header: q.does_csv_contain_header.unwrap_or(false),
        table_id: table.id,
        table_dir: metastore.table_dir(table.id),
        schema: table.schema.clone(),
        mapping,
        explicit_mapping: q.destination_columns.is_some(),
        files: read_files(table)?,
    })
}

fn column_mapping(schema: &Schema, columns: &[String]) -> Result<Vec<usize>, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut mapping = Vec::with_capacity(columns.len());
    let mut seen = HashSet::new();
    for name in columns {
        match schema.index_of(name) {
            None => problems.push(Problem::with_context(
                "destination column does not exist in table",
                name,
            )),
            Some(_) if !seen.insert(name.as_str()) => {
                problems.push(Problem::with_context("destination column listed twice", name))
            }
            Some(i) => mapping.push(i),
        }
    }
    for field in schema.fields() {
        if !columns.contains(&field.name) {
            problems.push(Problem::with_context(
                "table column has no source column",
                &field.name,
            ));
        }
    }
    if problems.is_empty() {
        Ok(mapping)
    } else {
        Err(problems)
    }
}

fn plan_select(q: &SelectQuery, metastore: &Metastore) -> Result<ScanPlan, Vec<Problem>> {
    let table = metastore
        .get_by_name(&q.table_name)
        .ok_or_else(|| vec![table_not_found(&q.table_name)])?;
    Ok(ScanPlan {
        schema: table.schema.clone(),
        table_dir: metastore.table_dir(table.id),
        segments: table.segments.clone(),
        files: read_files(table)?,
    })
}

fn read_files(table: &TableEntry) -> Result<OwnedRwLockReadGuard<()>, Vec<Problem>> {
    table
        .files
        .clone()
        .try_read_owned()
        .map_err(|_| vec![table_not_found(&table.name)])
}

fn table_not_found(name: &str) -> Problem {
    Problem::with_context("table does not exist", name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{ColumnType, Field};

    fn setup() -> (tempfile::TempDir, Metastore) {
        let dir = tempfile::tempdir().unwrap();
        let mut ms = Metastore::open(dir.path()).unwrap();
        ms.create_table(
            "peoplemixed",
            Schema::new(vec![
                Field::new("id", ColumnType::Int64),
                Field::new("age", ColumnType::Int64),
                Field::new("name", ColumnType::Varchar),
                Field::new("surname", ColumnType::Varchar),
            ]),
        )
        .unwrap();
        (dir, ms)
    }

    fn copy(table: &str, columns: Option<&[&str]>) -> QueryDefinition {
        QueryDefinition::Copy(CopyQuery {
            source_filepath: "/data/x.csv".into(),
            destination_table_name: table.into(),
            destination_columns: columns.map(|c| c.iter().map(|s| s.to_string()).collect()),
            does_csv_contain_header: Some(true),
        })
    }

    fn copy_plan(p: Plan) -> CopyPlan {
        match p {
            Plan::Copy(c) => c,
            other => panic!("expected copy plan, got {other:?}"),
        }
    }

    #[test]
    fn copy_without_mapping_is_identity() {
        let (_dir, ms) = setup();
        let p = copy_plan(plan(&copy("peoplemixed", None), &ms).unwrap());
        assert_eq!(p.mapping, vec![0, 1, 2, 3]);
        assert!(!p.explicit_mapping);
        assert!(p.has_header);
        assert_eq!(p.table_id, ms.get_by_name("peoplemixed").unwrap().id);
    }

    #[test]
    fn copy_mapping_maps_csv_column_to_table_column() {
        let (_dir, ms) = setup();
        let def = copy("peoplemixed", Some(&["id", "name", "surname", "age"]));
        let p = copy_plan(plan(&def, &ms).unwrap());
        assert_eq!(p.mapping, vec![0, 2, 3, 1]);
        assert!(p.explicit_mapping);
    }

    #[test]
    fn copy_mapping_problems_are_collected() {
        let (_dir, ms) = setup();
        let def = copy("peoplemixed", Some(&["id", "id", "nope"]));
        let problems = plan(&def, &ms).unwrap_err();
        let contexts: Vec<_> = problems.iter().map(|p| p.context.as_deref().unwrap()).collect();
        assert_eq!(contexts, vec!["id", "nope", "age", "name", "surname"]);
    }

    #[test]
    fn unknown_table_fails() {
        let (_dir, ms) = setup();
        assert_eq!(plan(&copy("nope", None), &ms).unwrap_err().len(), 1);
        let select = QueryDefinition::Select(SelectQuery {
            table_name: "nope".into(),
        });
        assert_eq!(plan(&select, &ms).unwrap_err().len(), 1);
    }

    #[test]
    fn select_takes_segment_snapshot() {
        let (_dir, mut ms) = setup();
        let id = ms.get_by_name("peoplemixed").unwrap().id;
        ms.commit_segment(
            id,
            Segment::new("s1.isbd", 5),
        )
        .unwrap();
        let select = QueryDefinition::Select(SelectQuery {
            table_name: "peoplemixed".into(),
        });
        let Plan::Scan(scan) = plan(&select, &ms).unwrap() else {
            panic!("expected scan plan");
        };
        ms.commit_segment(
            id,
            Segment::new("s2.isbd", 5),
        )
        .unwrap();
        assert_eq!(scan.segments.len(), 1);
        assert_eq!(scan.table_dir, ms.table_dir(id));
    }
}
