//! Read-only schema introspection JSON (the `iris::wasm::introspect_schema_json` path).
//!
//! Hosts that cannot open a project from disk use this to preview the
//! generator's view of a schema source without writing any files.

use data_model::{DataObject, DataValue};
use odm_generate::GenerationModel;

/// Read-only schema introspection JSON (`GenerationModel` shape).
pub fn introspect_schema_json(source: &str) -> String {
    match GenerationModel::from_vos_schema(source) {
        Ok(model) => model_to_introspect_json(&model),
        Err(err) => introspect_error_json(&err.to_string()),
    }
}

fn text(value: &str) -> DataValue {
    DataValue::String(value.to_owned())
}

fn optional_text(value: Option<&str>) -> DataValue {
    match value {
        Some(value) => text(value),
        None => DataValue::Null,
    }
}

fn model_to_introspect_json(model: &GenerationModel) -> String {
    let tables = model
        .tables
        .iter()
        .map(|table| {
            let fields = table
                .fields
                .iter()
                .map(|field| {
                    let mut object = DataObject::with_capacity(6);
                    object.insert("name", text(&field.name));
                    object.insert("optional", DataValue::Bool(field.optional));
                    object.insert("primary", DataValue::Bool(field.primary));
                    if let Some(target) = &field.reference_target {
                        object.insert("reference_target", text(target));
                    }
                    object.insert("rust_ty", text(&field.rust_ty));
                    object.insert("vos_type", text(&field.vos_type));
                    DataValue::Object(object)
                })
                .collect::<Vec<_>>();
            let mut object = DataObject::with_capacity(3);
            object.insert("fields", DataValue::Array(fields));
            object.insert("name", text(&table.name));
            object.insert("rust_type", text(&table.rust_type));
            DataValue::Object(object)
        })
        .collect::<Vec<_>>();
    let macros = model
        .macros
        .iter()
        .map(|macro_def| {
            let params = macro_def
                .params
                .iter()
                .map(|param| {
                    let mut object = DataObject::with_capacity(3);
                    object.insert("name", text(&param.name));
                    object.insert("ts_type", text(&param.ts_type));
                    object.insert("vos_type", text(&param.vos_type));
                    DataValue::Object(object)
                })
                .collect::<Vec<_>>();
            let mut object = DataObject::with_capacity(3);
            object.insert("name", text(&macro_def.name));
            object.insert("params", DataValue::Array(params));
            object.insert("return_type", text(&macro_def.return_type));
            DataValue::Object(object)
        })
        .collect::<Vec<_>>();
    let operations = model
        .operations
        .iter()
        .map(|op| {
            let params = op
                .params
                .iter()
                .map(|param| {
                    let mut object = DataObject::with_capacity(3);
                    object.insert("name", text(&param.name));
                    object.insert("ts_type", text(&param.ts_type));
                    object.insert("vos_type", text(&param.vos_type));
                    DataValue::Object(object)
                })
                .collect::<Vec<_>>();
            let mut object = DataObject::with_capacity(6);
            object.insert("identity_key", optional_text(op.identity_key.as_deref()));
            object.insert("kind", text(&op.kind));
            object.insert("name", text(&op.name));
            object.insert("operation_id", text(&op.operation_id));
            object.insert("params", DataValue::Array(params));
            object.insert("return_type", optional_text(op.return_type.as_deref()));
            DataValue::Object(object)
        })
        .collect::<Vec<_>>();
    let mut root = DataObject::with_capacity(7);
    root.insert("error", DataValue::Null);
    root.insert("generator_version", text(&model.generator_version));
    root.insert("macros", DataValue::Array(macros));
    root.insert("ok", DataValue::Bool(true));
    root.insert("operations", DataValue::Array(operations));
    root.insert("schema_fingerprint", text(&model.schema_fingerprint));
    root.insert("tables", DataValue::Array(tables));
    DataValue::Object(root).to_string()
}

fn introspect_error_json(err: &str) -> String {
    let mut root = DataObject::with_capacity(7);
    root.insert("error", text(err));
    root.insert("generator_version", text(""));
    root.insert("macros", DataValue::Array(Vec::new()));
    root.insert("ok", DataValue::Bool(false));
    root.insert("operations", DataValue::Array(Vec::new()));
    root.insert("schema_fingerprint", text(""));
    root.insert("tables", DataValue::Array(Vec::new()));
    DataValue::Object(root).to_string()
}
