pub mod compaction;
pub mod definition;
pub mod executor;
pub mod planner;
pub mod result;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use serde::Serialize;
use uuid::Uuid;

use crate::metastore::{Metastore, MetastoreError, TableId};
use definition::QueryDefinition;
use compaction::Compactor;
use result::ResultFile;

pub type QueryId = Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

impl Problem {
    pub fn new(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            context: None,
        }
    }

    pub fn with_context(error: impl Into<String>, context: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            context: Some(context.into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum QueryStatus {
    Created,
    Planning,
    Running,
    Completed,
    Failed,
}

#[derive(Debug)]
pub enum QueryState {
    Created,
    Planning,
    Running,
    Completed(Option<Arc<ResultFile>>),
    Failed(Vec<Problem>),
}

impl QueryState {
    fn status(&self) -> QueryStatus {
        match self {
            QueryState::Created => QueryStatus::Created,
            QueryState::Planning => QueryStatus::Planning,
            QueryState::Running => QueryStatus::Running,
            QueryState::Completed(_) => QueryStatus::Completed,
            QueryState::Failed(_) => QueryStatus::Failed,
        }
    }
}

pub struct QueryEntry {
    pub id: QueryId,
    pub definition: QueryDefinition,
    state: Mutex<QueryState>,
}

impl QueryEntry {
    pub fn status(&self) -> QueryStatus {
        self.state.lock().unwrap().status()
    }

    pub fn is_result_available(&self) -> bool {
        matches!(*self.state.lock().unwrap(), QueryState::Completed(Some(_)))
    }

    pub fn problems(&self) -> Option<Vec<Problem>> {
        match &*self.state.lock().unwrap() {
            QueryState::Failed(p) => Some(p.clone()),
            _ => None,
        }
    }

    pub fn result(&self) -> Option<Arc<ResultFile>> {
        match &*self.state.lock().unwrap() {
            QueryState::Completed(r) => r.clone(),
            _ => None,
        }
    }

    pub fn flush_result(&self) {
        if let QueryState::Completed(r) = &mut *self.state.lock().unwrap() {
            *r = None;
        }
    }

    fn set(&self, state: QueryState) {
        *self.state.lock().unwrap() = state;
    }
}

#[derive(Default)]
struct Registry {
    by_id: HashMap<QueryId, Arc<QueryEntry>>,
    order: Vec<QueryId>,
}

pub struct Engine {
    pub metastore: Mutex<Metastore>,
    queries: RwLock<Registry>,
    results_dir: PathBuf,
    compactor: OnceLock<Arc<Compactor>>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(c) = self.compactor.get() {
            c.stop();
        }
    }
}

impl Engine {
    pub fn new(metastore: Metastore, compaction_factor: u64) -> std::io::Result<Arc<Self>> {
        if compaction_factor == 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "compaction factor must be 0 (disabled) or at least 2",
            ));
        }
        let results_dir = metastore.data_dir().join("results");
        if results_dir.exists() {
            std::fs::remove_dir_all(&results_dir)?;
        }
        std::fs::create_dir_all(&results_dir)?;
        let engine = Arc::new(Self {
            metastore: Mutex::new(metastore),
            queries: RwLock::default(),
            results_dir,
            compactor: OnceLock::new(),
        });
        if compaction_factor >= 2 {
            let compactor = Compactor::start(compaction_factor, Arc::downgrade(&engine));
            let _ = engine.compactor.set(compactor);
        }
        Ok(engine)
    }

    pub fn query(&self, id: QueryId) -> Option<Arc<QueryEntry>> {
        self.queries.read().unwrap().by_id.get(&id).cloned()
    }

    pub fn queries(&self) -> Vec<Arc<QueryEntry>> {
        let reg = self.queries.read().unwrap();
        reg.order.iter().map(|id| reg.by_id[id].clone()).collect()
    }

    pub async fn delete_table(self: &Arc<Self>, id: TableId) -> Result<(), MetastoreError> {
        let engine = self.clone();
        let (dropped, dir) = tokio::task::spawn_blocking(move || {
            let mut ms = engine.metastore.lock().unwrap();
            ms.drop_table(id).map(|t| (t, ms.table_dir(id)))
        })
        .await
        .map_err(|e| MetastoreError::Io(std::io::Error::other(e)))??;

        tokio::spawn(async move {
            let _writer = dropped.files.clone().write_owned().await;
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
        });
        Ok(())
    }

    pub fn submit(self: &Arc<Self>, definition: QueryDefinition) -> QueryId {
        let entry = Arc::new(QueryEntry {
            id: Uuid::new_v4(),
            definition,
            state: Mutex::new(QueryState::Created),
        });
        {
            let mut reg = self.queries.write().unwrap();
            reg.by_id.insert(entry.id, entry.clone());
            reg.order.push(entry.id);
        }

        let engine = self.clone();
        let id = entry.id;
        tokio::spawn(async move {
            let job = entry.clone();
            if tokio::task::spawn_blocking(move || engine.run(&job))
                .await
                .is_err()
            {
                entry.set(QueryState::Failed(vec![Problem::new(
                    "internal error: query execution panicked",
                )]));
            }
        });
        id
    }

    fn run(&self, entry: &QueryEntry) {
        entry.set(QueryState::Planning);
        let plan = planner::plan(&entry.definition, &self.metastore.lock().unwrap());
        let plan = match plan {
            Ok(plan) => plan,
            Err(problems) => return entry.set(QueryState::Failed(problems)),
        };
        entry.set(QueryState::Running);
        let result_path = self.results_dir.join(format!("{}.isbd", entry.id));
        let is_copy = matches!(plan, planner::Plan::Copy(_));
        let outcome = executor::execute(plan, &self.metastore, &result_path);
        if is_copy && outcome.is_ok() {
            if let Some(c) = self.compactor.get() {
                c.notify();
            }
        }
        entry.set(match outcome {
            Ok(output) => QueryState::Completed(output.map(Arc::new)),
            Err(problems) => QueryState::Failed(problems),
        });
    }
}
