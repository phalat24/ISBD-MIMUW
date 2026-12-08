use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QueryDefinition {
    Copy(CopyQuery),
    Select(SelectQuery),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyQuery {
    pub source_filepath: String,
    pub destination_table_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_columns: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does_csv_contain_header: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectQuery {
    pub table_name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_both_variants() {
        let copy: QueryDefinition = serde_json::from_value(json!({
            "sourceFilepath": "/data/a.csv",
            "destinationTableName": "people",
            "doesCsvContainHeader": true
        }))
        .unwrap();
        assert!(matches!(copy, QueryDefinition::Copy(ref c) if c.does_csv_contain_header == Some(true)));

        let select: QueryDefinition =
            serde_json::from_value(json!({"tableName": "people"})).unwrap();
        assert_eq!(
            select,
            QueryDefinition::Select(SelectQuery {
                table_name: "people".into()
            })
        );

        assert!(serde_json::from_value::<QueryDefinition>(json!({"columnClauses": []})).is_err());
    }

    #[test]
    fn echo_omits_absent_optionals() {
        let copy = QueryDefinition::Copy(CopyQuery {
            source_filepath: "/a.csv".into(),
            destination_table_name: "t".into(),
            destination_columns: None,
            does_csv_contain_header: None,
        });
        assert_eq!(
            serde_json::to_value(&copy).unwrap(),
            json!({"sourceFilepath": "/a.csv", "destinationTableName": "t"})
        );
    }
}
