//! Explicit PostgreSQL-to-VOS schema planning.
//!
//! JSONB has no universal relational shape. A migration must therefore name the
//! target type of every JSONB column or deliberately classify it as dynamic
//! `any`. This module never infers a structure from sample keys.

use std::collections::BTreeMap;

use crate::{ColumnDef, Error, TableShape};

/// Target of one PostgreSQL `jsonb` column in VOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonbTarget {
    /// A caller-supplied named `class` or closed `structure`.
    Named(String),
    /// Genuinely dynamic values handled by native `any`.
    Any,
}

/// VOS mapping plan for one source table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VosTablePlan {
    /// Complete named-type declarations required by this table.
    pub named_types: Vec<String>,
    /// Explicit `jsonb` target by source column name.
    pub jsonb: BTreeMap<String, JsonbTarget>,
}

/// Render the named declarations and VOS table for one PostgreSQL shape.
pub fn render_vos_schema(shape: &TableShape, plan: &VosTablePlan) -> Result<String, Error> {
    let primary = shape.order_columns().unwrap_or_default();
    if primary.len() > 1 {
        return Err(Error::Unsupported(format!(
            "table `{}` has a composite primary key with no single VOS `@@id` mapping",
            shape.name
        )));
    }
    let primary = primary.first().map(String::as_str);
    validate_identifier(&shape.name)?;
    let mut out = String::new();
    for declaration in &plan.named_types {
        if declaration.trim().is_empty() {
            return Err(Error::Unsupported("VOS named-type declarations must not be empty".into()));
        }
        out.push_str(declaration.trim());
        out.push_str("\n\n");
    }
    out.push_str(&format!("table {} {{\n", shape.name));
    if let Some(primary) = primary {
        let column = shape.column(primary).expect("primary key came from a column");
        out.push_str(&format!("    @@id: {}\n", vos_type(column, plan, false)?));
    }
    for column in &shape.columns {
        validate_identifier(&column.name)?;
        if Some(column.name.as_str()) == primary {
            continue;
        }
        out.push_str(&format!("    {}: {}\n", column.name, vos_type(column, plan, column.nullable)?));
    }
    out.push_str("}\n");
    Ok(out)
}

fn validate_identifier(name: &str) -> Result<(), Error> {
    let mut chars = name.chars();
    let valid_start = chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_');
    if valid_start && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
        Ok(())
    }
    else {
        Err(Error::Unsupported(format!("`{name}` is not a safe VOS identifier")))
    }
}

fn vos_type(column: &ColumnDef, plan: &VosTablePlan, nullable: bool) -> Result<String, Error> {
    let base = match column.udt.as_str() {
        "int2" | "int4" | "int8" => "i64".to_owned(),
        "float4" | "float8" => "f64".to_owned(),
        "bool" => "bool".to_owned(),
        "varchar" | "bpchar" | "text" => "utf8".to_owned(),
        "uuid" => "uuid".to_owned(),
        "date" => "date".to_owned(),
        "time" => "time".to_owned(),
        "timestamp" | "timestamptz" => "datetime".to_owned(),
        "bytea" => "bytes".to_owned(),
        "numeric" | "decimal" => match (column.numeric_precision, column.numeric_scale) {
            (Some(precision), Some(scale)) if precision > 0 && scale <= precision => format!("Decimal<{precision}, {scale}>"),
            _ => return Err(Error::Unsupported(format!("numeric column `{}` needs explicit precision and scale", column.name))),
        },
        "jsonb" | "json" => match plan.jsonb.get(&column.name) {
            Some(JsonbTarget::Named(path)) if !path.trim().is_empty() => path.trim().to_owned(),
            Some(JsonbTarget::Any) => "any".to_owned(),
            Some(JsonbTarget::Named(_)) => return Err(Error::Unsupported(format!("jsonb column `{}` has an empty named type", column.name))),
            None => {
                return Err(Error::Unsupported(format!(
                    "jsonb column `{}` requires an explicit named-type or `any` migration plan",
                    column.name
                )));
            }
        },
        other => return Err(Error::Unsupported(format!("column `{}` has source type `{other}` with no VOS mapping", column.name))),
    };
    Ok(if nullable { format!("{base}?") } else { base })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, udt: &str, primary: bool) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: udt.into(),
            udt: udt.into(),
            max_length: None,
            numeric_precision: None,
            numeric_scale: None,
            nullable: !primary,
            default: None,
            primary,
        }
    }

    #[test]
    fn jsonb_requires_an_explicit_destination() {
        let shape = TableShape { name: "events".into(), columns: vec![column("id", "int8", true), column("payload", "jsonb", false)] };
        let error = render_vos_schema(&shape, &VosTablePlan::default()).expect_err("unplanned jsonb must fail");
        assert!(error.to_string().contains("payload"));
        assert!(error.to_string().contains("any"));
    }

    #[test]
    fn fixed_and_dynamic_jsonb_columns_keep_distinct_targets() {
        let shape = TableShape {
            name: "events".into(),
            columns: vec![column("id", "int8", true), column("account", "jsonb", false), column("payload", "jsonb", false)],
        };
        let plan = VosTablePlan {
            named_types: vec!["structure AccountPayload { tier: utf8 }".into()],
            jsonb: BTreeMap::from([
                ("account".into(), JsonbTarget::Named("AccountPayload".into())),
                ("payload".into(), JsonbTarget::Any),
            ]),
        };
        let schema = render_vos_schema(&shape, &plan).unwrap();
        assert!(schema.contains("structure AccountPayload"));
        assert!(schema.contains("account: AccountPayload?"));
        assert!(schema.contains("payload: any?"));
        assert!(schema.contains("@@id: i64"));
    }
}
