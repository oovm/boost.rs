use std::collections::BTreeMap;

use data_model::{DataObject, DataValue};

/// Normalize an IR JSON value for semantic equality.
pub fn normalize_value(value: DataValue) -> DataValue {
    match value {
        DataValue::Object(map) => {
            let mut fields = map.into_fields();
            fields.sort_by(|left, right| left.0.cmp(&right.0));
            let mut out: BTreeMap<String, DataValue> = BTreeMap::new();
            for (k, v) in fields {
                if k == "span" {
                    continue;
                }
                let nv = normalize_value(v);
                if k == "raw" && nv == DataValue::Bool(false) {
                    continue;
                }
                if k == "type" {
                    // keep type
                }
                if let (Some(DataValue::String(t)), DataValue::String(text)) = (
                    out.get("type").cloned().or_else(|| if k == "type" { Some(nv.clone()) } else { None }),
                    &nv,
                ) {
                    if t == "Text" && k == "value" && text.is_empty() {
                        return DataValue::Null;
                    }
                }
                out.insert(k, nv);
            }
            // Drop empty Text objects
            if out.get("type") == Some(&DataValue::String("Text".into()))
                && out.get("value") == Some(&DataValue::String(String::new()))
            {
                return DataValue::Null;
            }
            let mut object = DataObject::with_capacity(out.len());
            for (k, v) in out {
                object.insert(k, v);
            }
            DataValue::Object(object)
        }
        DataValue::Array(items) => DataValue::Array(
            items.into_iter().map(normalize_value).filter(|v| !v.is_null()).collect(),
        ),
        other => other,
    }
}
