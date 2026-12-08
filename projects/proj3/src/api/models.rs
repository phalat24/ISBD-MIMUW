use serde::{Deserialize, Serialize};

use crate::data::Field;
use crate::metastore::TableId;
use crate::query::definition::QueryDefinition;
use crate::query::{QueryId, QueryStatus};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSchema {
    pub name: String,
    pub columns: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShallowTable {
    pub table_id: TableId,
    pub name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInformation {
    pub interface_version: &'static str,
    pub version: &'static str,
    pub author: &'static str,
    pub uptime: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecuteQueryRequest {
    pub query_definition: QueryDefinition,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShallowQuery {
    pub query_id: QueryId,
    pub status: QueryStatus,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryInfo {
    pub query_id: QueryId,
    pub status: QueryStatus,
    pub is_result_available: bool,
    pub query_definition: QueryDefinition,
}
