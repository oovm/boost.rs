//! 进程内门面往返：VOS schema、写入、查询、重启后仍在。

use std::path::{Path, PathBuf};

use yydb::{DatabaseWrite, EmbedDb, EmbedError, Value, json};

const SCHEMA: &str = r#"
table Message {
    @@id: i64
    conversation: utf8
    seq: i64
    text: utf8
}
"#;

fn temp_yydx(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("yydb-inprocess-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("app.yydx")
}

fn params(pairs: &[(&str, Value)]) -> std::collections::BTreeMap<String, Value> {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn insert(db: &impl DatabaseWrite, id: i64, conversation: &str, seq: i64, text: &str) {
    db.execute(
        "Message.insert({ id: $id, conversation: $conversation, seq: $seq, text: $text })",
        &params(&[
            ("id", Value::I64(id)),
            ("conversation", Value::Text(conversation.to_owned())),
            ("seq", Value::I64(seq)),
            ("text", Value::Text(text.to_owned())),
        ]),
    )
    .expect("insert message");
}

fn select(db: &EmbedDb, conversation: &str) -> Vec<Value> {
    db.query(
        "Message.all().filter(x => x.conversation == $conversation).collect()",
        &params(&[("conversation", Value::Text(conversation.to_owned()))]),
    )
    .expect("select messages")
    .rows
    .into_iter()
    .map(|mut row| row.remove("text").unwrap_or(Value::Null))
    .collect()
}

fn select_rows(db: &EmbedDb, conversation: &str) -> Vec<std::collections::BTreeMap<String, Value>> {
    db.query(
        "Message.all().filter(x => x.conversation == $conversation).collect()",
        &params(&[("conversation", Value::Text(conversation.to_owned()))]),
    )
    .expect("select messages")
    .rows
}

#[test]
fn in_memory_roundtrip() {
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    insert(&db, 1, "c-1", 1, "hello");
    insert(&db, 2, "c-1", 2, "world");

    let rows = select_rows(&db, "c-1");
    assert_eq!(rows.len(), 2, "rows: {rows:?}");
    assert_eq!(rows[0].get("text"), Some(&Value::Text("hello".into())));
    assert_eq!(rows[0].get("seq"), Some(&Value::I64(1)));
    let result = db.query("Message.all().collect()", &Default::default()).unwrap();
    let id = result.columns.iter().find(|column| column.name == "id").unwrap();
    assert!(id.field_id.is_some(), "stored columns carry durable field ids: {id:?}");
}

#[test]
fn schema_kind_filter_isolates_conversations() {
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    insert(&db, 1, "c-1", 1, "one");
    insert(&db, 2, "c-2", 1, "two");

    assert_eq!(select(&db, "c-1").len(), 1);
    assert_eq!(select(&db, "c-2").len(), 1);
    assert!(select(&db, "c-3").is_empty());
}

#[test]
fn yydx_file_survives_reopen() {
    let path = temp_yydx("reopen");
    {
        let db = EmbedDb::open(&path).unwrap();
        db.ensure_schema(SCHEMA).unwrap();
        insert(&db, 1, "c-1", 1, "persisted");
        assert!(db.schema_version().unwrap().is_some());
    }
    assert!(Path::new(&path).is_file(), "main file missing: {}", path.display());

    let reopened = EmbedDb::open(&path).unwrap();
    let rows = select_rows(&reopened, "c-1");
    assert_eq!(rows.len(), 1, "rows after reopen: {rows:?}");
    assert_eq!(rows[0].get("text"), Some(&Value::Text("persisted".into())));
}

#[test]
fn a_record_larger_than_one_leaf_page_round_trips() {
    let path = temp_yydx("large-record");
    let text = "yydb-large-record-".repeat(400);
    assert!(text.len() > 6_000, "the fixture must exceed one leaf page");
    {
        let db = EmbedDb::open(&path).unwrap();
        db.ensure_schema(SCHEMA).unwrap();
        insert(&db, 1, "c-1", 1, &text);
    }

    let reopened = EmbedDb::open(&path).unwrap();
    let rows = select_rows(&reopened, "c-1");
    assert_eq!(rows.len(), 1, "rows after reopen: {rows:?}");
    assert_eq!(rows[0].get("text"), Some(&Value::Text(text.clone())));

    insert(&reopened, 2, "c-2", 1, "short");
    insert(&reopened, 3, "c-3", 1, &"z".repeat(9_000));
    assert_eq!(select_rows(&reopened, "c-2")[0].get("text"), Some(&Value::Text("short".into())));
    assert_eq!(select_rows(&reopened, "c-3")[0].get("text"), Some(&Value::Text("z".repeat(9_000))));
}

#[test]
fn a_second_open_reports_busy() {
    let path = temp_yydx("busy");
    let first = EmbedDb::open(&path).unwrap();
    let second = EmbedDb::open(&path).expect_err("a second handle must be refused");
    assert!(second.to_string().contains("database busy"), "unexpected error: {second}");
    drop(first);
    EmbedDb::open(&path).expect("the path reopens once every handle is released");
}

#[test]
fn open_shared_reuses_one_handle() {
    let path = temp_yydx("shared");
    let first = EmbedDb::open_shared(&path).unwrap();
    let second = EmbedDb::open_shared(&path).unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &second), "the same path must share one handle");
    assert!(EmbedDb::open(&path).is_err(), "an exclusive open must not coexist with a shared one");
    drop(first);
    drop(second);
    EmbedDb::open(&path).expect("the path reopens after every shared handle is released");
}

#[test]
fn the_handle_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<EmbedDb>();
}

#[test]
fn optional_reference_and_list_columns_round_trip() {
    const CONTAINER_SCHEMA: &str = r#"
table Owner {
    @@id: utf8
    label: utf8
}

table Item {
    @@id: i64
    note: utf8?
    owner: &Owner
    tags: [utf8]
    scores: [i64]
}
"#;
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(CONTAINER_SCHEMA).unwrap();
    db.execute(
        "Item.insert({ id: $id, note: $note, owner: $owner, tags: $tags, scores: $scores })",
        &params(&[
            ("id", Value::I64(1)),
            ("note", Value::Null),
            ("owner", Value::Text("o1".into())),
            ("tags", Value::List(vec![Value::Text("a".into()), Value::Text("b".into())])),
            ("scores", Value::List(vec![Value::I64(4), Value::I64(9)])),
        ]),
    )
    .expect("container insert binds");

    let result = db.query("Item.all().collect()", &Default::default()).unwrap();
    assert_eq!(result.rows.len(), 1, "rows: {:?}", result.rows);
    assert_eq!(result.rows[0]["note"], Value::Null);
    assert_eq!(result.rows[0]["owner"], Value::Text("o1".into()));
    assert_eq!(result.rows[0]["tags"], Value::List(vec![Value::Text("a".into()), Value::Text("b".into())]));
    assert_eq!(result.rows[0]["scores"], Value::List(vec![Value::I64(4), Value::I64(9)]));
}

#[test]
fn rejects_non_yydx_path() {
    let dir = std::env::temp_dir().join(format!("yydb-inprocess-bad-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let error = EmbedDb::open(dir.join("app.db")).expect_err("must reject non-yydx path");
    assert!(error.to_string().contains("yydx"), "unexpected error: {error}");
}

#[test]
fn query_profiled_matches_query_and_reports_stages() {
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    for seq in 1..=5 {
        insert(&db, seq, "c-1", seq, &format!("m{seq}"));
    }
    insert(&db, 100, "c-2", 1, "other");

    let source = "Message.all().filter(x => x.conversation == $conversation).collect()";
    let bound = params(&[("conversation", Value::Text("c-1".into()))]);
    let plain = db.query(source, &bound).unwrap();
    let (profiled, profile) = db.query_profiled(source, &bound).unwrap();
    assert_eq!(profiled.rows, plain.rows, "profiled rows must match the plain path");
    assert_eq!(profile.emitted_rows, 5);
    assert!(profile.scanned_rows >= 5, "the filter must walk the table: {}", profile.scanned_rows);
    assert!(profile.total_ns() > 0, "every stage timing cannot be zero: {profile:?}");

    let missing = db.query_profiled(source, &Default::default()).expect_err("a declared parameter must be bound");
    assert!(missing.to_string().contains("conversation"), "unexpected error: {missing}");
}

#[test]
fn transaction_commits_and_rolls_back_as_one_unit() {
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(SCHEMA).unwrap();

    db.transaction(|tx| {
        insert(tx, 1, "c-1", 1, "kept-a");
        insert(tx, 2, "c-1", 2, "kept-b");
        Ok(())
    })
    .expect("commit");
    assert_eq!(db.query("Message.all().collect()", &Default::default()).unwrap().rows.len(), 2);

    let failure = db
        .transaction(|tx| -> yydb::Result<()> {
            insert(tx, 3, "c-1", 3, "rolled-back");
            Err(EmbedError::UnsupportedValue("boom".to_string()))
        })
        .expect_err("the body error must roll the write back");
    assert!(failure.to_string().contains("boom"), "unexpected error: {failure}");
    assert_eq!(db.query("Message.all().collect()", &Default::default()).unwrap().rows.len(), 2);

    db.transaction(|tx| {
        insert(tx, 4, "c-2", 1, "inside");
        let seen = tx
            .query(
                "Message.all().filter(x => x.text == $b).collect()",
                &params(&[("b", Value::Text("inside".into()))]),
            )
            .unwrap();
        assert_eq!(seen.rows.len(), 1, "a transaction must read its own writes");
        Ok(())
    })
    .expect("commit");
    assert_eq!(db.query("Message.all().collect()", &Default::default()).unwrap().rows.len(), 3);
}

#[test]
fn large_schema_survives_reopen() {
    let mut document = String::new();
    for index in 0..8 {
        document.push_str(&format!(
            "table Sheet{index} {{\n    @@id: utf8\n    title: utf8\n    owner: utf8\n    body: utf8\n    revision: i64\n    updated_at: i64\n}}\n\n"
        ));
    }
    let path = temp_yydx("large-schema");
    {
        let db = EmbedDb::open(&path).unwrap();
        db.ensure_schema(&document).unwrap();
        db.execute(
            "Sheet7.insert({ id: $id, title: $title, owner: $owner, body: $body, revision: $revision, updated_at: $updated_at })",
            &params(&[
                ("id", Value::Text("s-1".into())),
                ("title", Value::Text("chunked".into())),
                ("owner", Value::Text("me".into())),
                ("body", Value::Text("bind".into())),
                ("revision", Value::I64(1)),
                ("updated_at", Value::I64(0)),
            ]),
        )
        .unwrap();
    }

    let reopened = EmbedDb::open(&path).unwrap();
    assert_eq!(reopened.schema_document().unwrap().as_deref(), Some(document.as_str()));
    let result = reopened.query("Sheet7.all().collect()", &Default::default()).unwrap();
    assert_eq!(result.rows.len(), 1, "rows after reopen: {:?}", result.rows);
    assert_eq!(result.rows[0]["title"], Value::Text("chunked".into()));

    reopened.migrate_schema(&format!("{document}\ntable Sheet8 {{\n    @@id: utf8\n    title: utf8\n}}\n")).unwrap();
    assert_eq!(reopened.query("Sheet7.all().collect()", &Default::default()).unwrap().rows.len(), 1);
}

const IDENTITY_SCHEMA: &str = r#"
class Profile {
    name: utf8
}

structure Address {
    zip: utf8
    country: utf8?
}

unite Contact {
    Email { address: utf8 },
    None,
}

enums State {
    Draft = 1,
    Published = 2,
}

flags Access {
    Read = 1,
    Write = 16,
}

table IdentityRecord {
    @@id: i64
    profile: Profile
    address: Address
    contact: Contact
    state: State
    access: Access
    dynamic: any?
}
"#;

fn row(fields: &[(&str, Value)]) -> Value {
    Value::Row(fields.iter().map(|(name, value)| ((*name).to_owned(), value.clone())).collect())
}

fn identity_params(dynamic: Value) -> std::collections::BTreeMap<String, Value> {
    params(&[
        ("id", Value::I64(1)),
        ("profile", row(&[("name", Value::Text("Ada".into()))])),
        ("address", row(&[("zip", Value::Text("100000".into())), ("country", Value::Text("CN".into()))])),
        ("contact", row(&[("Email", row(&[("address", Value::Text("ada@example.com".into()))]))])),
        ("state", Value::I64(2)),
        ("access", Value::I64(17)),
        ("dynamic", dynamic),
    ])
}

fn insert_identity(db: &impl DatabaseWrite, dynamic: Value) -> yydb::Result<()> {
    db.execute(
        "IdentityRecord.insert({ id: $id, profile: $profile, address: $address, contact: $contact, state: $state, access: $access, dynamic: $dynamic })",
        &identity_params(dynamic),
    )
}

#[test]
fn five_named_shapes_and_any_keep_identity_through_reopen() {
    let path = temp_yydx("identity-roundtrip");
    let dynamic = row(&[("tags", Value::List(vec![Value::Text("dynamic".into())])), ("count", Value::I64(7))]);
    {
        let db = EmbedDb::open(&path).unwrap();
        db.ensure_schema(IDENTITY_SCHEMA).unwrap();
        let schema = db.schema_view().unwrap().expect("schema view");
        for name in ["Profile", "Address", "Contact", "State", "Access"] {
            assert!(schema.type_by_path(&[name.to_owned()]).is_some(), "missing {name}");
        }
        let contact = schema.types.iter().find(|ty| ty.path == ["Contact"]).unwrap();
        assert_eq!(contact.variants[0].discriminant, 0);
        assert!(contact.variants[0].fields[0].field_id > 0, "variant payload needs a durable field id: {contact:?}");
        let state = schema.types.iter().find(|ty| ty.path == ["State"]).unwrap();
        assert_eq!(state.members.iter().map(|member| member.value).collect::<Vec<_>>(), [1, 2]);
        let access = schema.types.iter().find(|ty| ty.path == ["Access"]).unwrap();
        assert_eq!(access.members.iter().map(|member| member.value).collect::<Vec<_>>(), [1, 16]);
        insert_identity(&db, dynamic.clone()).unwrap();
    }
    let reopened = EmbedDb::open(&path).unwrap();
    let result = reopened.query("IdentityRecord.all().collect()", &Default::default()).unwrap();
    assert_eq!(result.rows.len(), 1);
    let stored = &result.rows[0];
    assert_eq!(stored["profile"], row(&[("name", Value::Text("Ada".into()))]));
    assert_eq!(stored["address"], row(&[("zip", Value::Text("100000".into())), ("country", Value::Text("CN".into()))]));
    assert_eq!(
        stored["contact"],
        Value::List(vec![Value::I64(0), row(&[("address", Value::Text("ada@example.com".into()))])])
    );
    assert_eq!(stored["state"], Value::I64(2));
    assert_eq!(stored["access"], Value::I64(17));
    assert_eq!(stored["dynamic"], dynamic);
    let dynamic_column = result.columns.iter().find(|column| column.name == "dynamic").unwrap_or_else(|| panic!("dynamic column missing: {:?}", result.columns));
    assert!(
        matches!(dynamic_column.ty.as_ref().and_then(|ty| ty.canonical.as_ref()), Some(schema_types::ResolvedCanonicalType::Optional(inner)) if matches!(inner.as_ref(), schema_types::ResolvedCanonicalType::Any)),
        "dynamic metadata: {dynamic_column:?}"
    );
}

#[test]
fn closed_structure_rejects_unknown_fields_from_normal_entry() {
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(IDENTITY_SCHEMA).unwrap();
    let unknown = row(&[("zip", Value::Text("100000".into())), ("country", Value::Text("CN".into())), ("district", Value::Text("x".into()))]);
    let mut params = identity_params(Value::Null);
    params.insert("address".into(), unknown);
    let error = db
        .execute(
            "IdentityRecord.insert({ id: $id, profile: $profile, address: $address, contact: $contact, state: $state, access: $access, dynamic: $dynamic })",
            &params,
        )
        .unwrap_err();
    assert!(error.to_string().contains("does not declare record member `district`"), "{error}");
}

#[test]
fn bytes_vector_and_file_values_round_trip_through_database_rows() {
    const SCHEMA: &str = r#"
table Payload {
    @@id: i64
    blob: bytes
    embedding: vector<2>
    attachment: file
}
"#;
    let path = temp_yydx("payload-roundtrip");
    let bytes = vec![0, 1, 2, 255];
    let vector = database_types::Vector::new(vec![1.0, 2.5]).unwrap();
    let content = b"file payload";
    let descriptor;
    {
        let db = EmbedDb::open(&path).unwrap();
        db.ensure_schema(SCHEMA).unwrap();
        descriptor = db.put_file(content, Some("payload.txt".into()), Some("text/plain".into())).unwrap();
        let mut params = params(&[
            ("id", Value::I64(1)),
            ("blob", Value::Bytes(bytes.clone())),
            ("embedding", Value::Vector(vector.clone())),
            ("attachment", Value::File(descriptor.clone())),
        ]);
        db.execute("Payload.insert({ id: $id, blob: $blob, embedding: $embedding, attachment: $attachment })", &params).unwrap();
        params.clear();
    }
    let reopened = EmbedDb::open(&path).unwrap();
    let result = reopened.query("Payload.all().collect()", &Default::default()).unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["blob"], Value::Bytes(bytes));
    assert_eq!(result.rows[0]["embedding"], Value::Vector(vector));
    let Value::File(stored) = &result.rows[0]["attachment"] else { panic!("missing file descriptor: {:?}", result.rows[0]) };
    assert_eq!(stored, &descriptor);
    assert_eq!(reopened.read_file(stored).unwrap(), content);
}

#[test]
fn json_adapter_preserves_containers_and_scalars() {
    let original = Value::List(vec![
        Value::Vector(database_types::Vector::new(vec![1.0, 2.5]).unwrap()),
        Value::Bytes(vec![0, 1, 255]),
        Value::Row([("nested".to_owned(), Value::Text("value".into()))].into_iter().collect()),
    ]);
    let encoded = json::to_value(&original);
    let decoded = json::from_value(&encoded).unwrap();
    assert_eq!(decoded, original);
}

#[test]
fn embed_memory_budget_refuses_oversized_state_in_memory() {
    let db = EmbedDb::open_in_memory().unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    let budget = 32 * 1024;
    db.set_memory_budget(budget).unwrap();
    assert_eq!(db.memory_budget(), Some(budget));
    assert!(db.memory_usage_bytes() <= budget);

    for id in 1..=5 {
        insert(&db, id, "c-1", id, &"a".repeat(2_000));
        assert!(db.memory_usage_bytes() <= budget, "usage {} exceeded {budget}", db.memory_usage_bytes());
    }
    let used_before = db.memory_usage_bytes();
    let error = db
        .execute(
            "Message.insert({ id: $id, conversation: $conversation, seq: $seq, text: $text })",
            &params(&[
                ("id", Value::I64(6)),
                ("conversation", Value::Text("c-1".into())),
                ("seq", Value::I64(6)),
                ("text", Value::Text("b".repeat(40 * 1024))),
            ]),
        )
        .expect_err("state beyond the budget must be refused");
    assert!(error.to_string().contains("memory budget exceeded"), "unexpected error: {error}");
    assert_eq!(db.memory_usage_bytes(), used_before, "a refused write must not grow state");
    assert_eq!(select(&db, "c-1").len(), 5);

    insert(&db, 7, "c-1", 7, "after");
    assert_eq!(select(&db, "c-1").len(), 6);
    db.set_memory_budget(0).unwrap();
    assert_eq!(db.memory_budget(), None);
}

#[test]
fn embed_memory_budget_keeps_file_database_bounded_while_committing() {
    let path = temp_yydx("memory-budget");
    {
        let db = EmbedDb::open(&path).unwrap();
        db.ensure_schema(SCHEMA).unwrap();
        let budget = 48 * 1024;
        db.set_memory_budget(budget).unwrap();
        let text = "m".repeat(1_500);
        for id in 1..=30 {
            insert(&db, id, "c-1", id, &text);
            assert!(db.memory_usage_bytes() <= budget, "usage {} exceeded {budget}", db.memory_usage_bytes());
        }
        assert!(db.memory_usage_bytes() <= budget);
    }
    let reopened = EmbedDb::open(&path).unwrap();
    assert_eq!(select_rows(&reopened, "c-1").len(), 30);
}
