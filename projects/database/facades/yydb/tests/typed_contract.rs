//! Public evidence for the shared typed logical-result contract.

use yydb::{EmbedDb, Value};

const SCHEMA: &str = r#"
structure Address { zip: utf8 }
enums State { Draft = 1, Published = 2 }
table Document {
    @@id: i64
    title: utf8
    address: Address
    state: State
}
"#;

#[test]
fn vos_and_sql_share_field_identity_and_native_values() {
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    let address = Value::Row([("zip".to_owned(), Value::Text("100000".into()))].into_iter().collect());
    let mut params = std::collections::BTreeMap::new();
    params.insert("id".into(), Value::I64(1));
    params.insert("title".into(), Value::Text("first".into()));
    params.insert("address".into(), address);
    params.insert("state".into(), Value::I64(2));
    db.execute("Document.insert({ id: $id, title: $title, address: $address, state: $state })", &params).unwrap();

    let vos = db.query("Document.all().collect()", &Default::default()).unwrap();
    let sql = db.query_sql_diagnostic("SELECT title, state, address FROM Document", &[]).unwrap();
    assert_eq!(vos.rows.len(), 1);
    assert_eq!(sql.rows.len(), 1);
    for name in ["title", "state", "address"] {
        let vos_column = vos.columns.iter().find(|column| column.name == name).unwrap();
        let sql_column = sql.columns.iter().find(|column| column.name == name).unwrap();
        assert_eq!(vos_column.field_id, sql_column.field_id, "field identity for {name}");
        assert_eq!(vos_column.table_type_id, sql_column.table_type_id);
        assert!(vos_column.field_id.is_some());
    }
    assert_eq!(vos.rows[0]["state"], Value::I64(2));
    assert_eq!(sql.rows[0]["state"], Value::I64(2));
}
