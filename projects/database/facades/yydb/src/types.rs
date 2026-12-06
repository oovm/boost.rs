//! Product-facing schema and result identity views.
//!
//! The metadata in this module is projected from the resolved catalog. Names
//! remain available for diagnostics and host display, but durable `type_id`,
//! `field_id`, variant discriminants and numeric member values are the
//! identities hosts must persist and compare.

use std::collections::BTreeMap;

use database_query::local::PreparedStatement;
use database_types::Value;
use schema_types::{ResolvedCanonicalType, ResolvedContract, ResolvedTypeContract, TypeContractKind};

/// Declaration kind of a named schema type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeKind {
    /// Persistent table.
    Table,
    /// Embedded named class.
    Class,
    /// Named numeric enumeration.
    Enums,
    /// Named bit set.
    Flags,
    /// Tagged union.
    Unite,
    /// Closed record structure.
    Structure,
}

impl From<TypeContractKind> for TypeKind {
    fn from(value: TypeContractKind) -> Self {
        match value {
            TypeContractKind::Table => Self::Table,
            TypeContractKind::Class => Self::Class,
            TypeContractKind::Enums => Self::Enums,
            TypeContractKind::Flags => Self::Flags,
            TypeContractKind::Unite => Self::Unite,
            TypeContractKind::Structure => Self::Structure,
        }
    }
}

/// One declared numeric member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberView {
    /// Current member name.
    pub name: String,
    /// Declared enum value or single flag bit.
    pub value: i64,
}

/// One payload field in a union variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantFieldView {
    /// Current field name.
    pub name: String,
    /// Durable payload field identity.
    pub field_id: u64,
    /// Declared field type.
    pub ty: TypeView,
}

/// One union variant and its closed payload shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantView {
    /// Current variant name.
    pub name: String,
    /// Durable discriminant.
    pub discriminant: i64,
    /// Payload fields.
    pub fields: Vec<VariantFieldView>,
}

/// One field of a named record or table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldView {
    /// Current field name.
    pub name: String,
    /// Durable field identity.
    pub field_id: u64,
    /// Physical virtual slot when the field is stored.
    pub virtual_field_index: Option<u32>,
    /// Declared field type.
    pub ty: TypeView,
}

/// A named type and its stable identity contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeView {
    /// Durable type identity. Zero only for a derived/anonymous result type.
    pub type_id: u64,
    /// Current canonical type path.
    pub path: Vec<String>,
    /// Declaration kind.
    pub kind: TypeKind,
    /// Whether the field or variant set is closed.
    pub closed: bool,
    /// Record/table fields.
    pub fields: Vec<FieldView>,
    /// Enum/flag members.
    pub members: Vec<MemberView>,
    /// Union variants.
    pub variants: Vec<VariantView>,
    /// Full canonical expression, including list/optional/reference wrappers.
    pub canonical: Option<ResolvedCanonicalType>,
}

/// Complete current schema identity projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaView {
    /// Schema revision supplied by the caller, when known.
    pub revision: Option<u32>,
    /// All declared types.
    pub types: Vec<TypeView>,
}

impl SchemaView {
    /// Projects a resolved contract without inferring identities from names.
    pub fn from_contract(contract: &ResolvedContract, revision: Option<u32>) -> Self {
        Self { revision, types: contract.types.iter().map(type_view).collect() }
    }

    /// Finds a type by durable identity.
    pub fn type_by_id(&self, type_id: u64) -> Option<&TypeView> {
        self.types.iter().find(|ty| ty.type_id == type_id)
    }

    /// Finds a type by its current canonical path.
    pub fn type_by_path(&self, path: &[String]) -> Option<&TypeView> {
        self.types.iter().find(|ty| ty.path == path)
    }
}

fn type_view(item: &ResolvedTypeContract) -> TypeView {
    TypeView {
        type_id: item.type_id,
        path: item.canonical_path.clone(),
        kind: item.kind.into(),
        closed: item.closed,
        fields: item
            .fields
            .iter()
            .map(|field| FieldView {
                name: field.canonical_name.clone(),
                field_id: field.field_id,
                virtual_field_index: field.virtual_field_index,
                ty: type_expression(&field.canonical_type),
            })
            .collect(),
        members: item.members.iter().map(|member| MemberView { name: member.canonical_name.clone(), value: member.value }).collect(),
        variants: item
            .variants
            .iter()
            .map(|variant| VariantView {
                name: variant.canonical_name.clone(),
                discriminant: variant.discriminant,
                fields: variant
                    .fields
                    .iter()
                    .map(|field| VariantFieldView {
                        name: field.canonical_name.clone(),
                        field_id: field.field_id,
                        ty: type_expression(&field.canonical_type),
                    })
                    .collect(),
            })
            .collect(),
        canonical: None,
    }
}

/// Projects a canonical expression while retaining wrappers and user type IDs.
pub fn type_expression(ty: &ResolvedCanonicalType) -> TypeView {
    let mut view = match ty {
        ResolvedCanonicalType::User { path, type_id } => TypeView {
            type_id: *type_id,
            path: path.clone(),
            kind: TypeKind::Class,
            closed: false,
            fields: Vec::new(),
            members: Vec::new(),
            variants: Vec::new(),
            canonical: Some(ty.clone()),
        },
        ResolvedCanonicalType::Reference(inner) | ResolvedCanonicalType::Optional(inner) | ResolvedCanonicalType::List(inner) => {
            type_expression(inner)
        }
        _ => TypeView {
            type_id: 0,
            path: Vec::new(),
            kind: TypeKind::Class,
            closed: false,
            fields: Vec::new(),
            members: Vec::new(),
            variants: Vec::new(),
            canonical: Some(ty.clone()),
        },
    };
    // The outermost expression is authoritative: wrappers must not disappear
    // from the public result metadata even when the inner named ID is retained.
    view.canonical = Some(ty.clone());
    view
}

/// One result column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnView {
    /// Output column name.
    pub name: String,
    /// Source table when the column originates in one stored field.
    pub table_type_id: Option<u64>,
    /// Source durable field identity. `None` for computed columns.
    pub field_id: Option<u64>,
    /// Declared source type, or `None` for a computed/unknown expression.
    pub ty: Option<TypeView>,
}

/// Native rows plus their result-column identity metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultSet {
    /// Column metadata in output order.
    pub columns: Vec<ColumnView>,
    /// Rows keyed by output column name.
    pub rows: Vec<BTreeMap<String, Value>>,
}

impl ResultSet {
    /// Wraps already-decoded rows and derives source metadata from the plan.
    pub fn from_rows(stmt: &PreparedStatement, contract: Option<&ResolvedContract>, rows: Vec<BTreeMap<String, Value>>) -> Self {
        let output_names = rows.first().map(|row| row.keys().cloned().collect::<Vec<_>>());
        let names = output_names.unwrap_or_else(|| projected_names(stmt));
        let columns = names.into_iter().map(|name| column_view(stmt, contract, &name)).collect();
        Self { columns, rows }
    }

    /// Number of returned rows.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the result contains no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

fn projected_names(stmt: &PreparedStatement) -> Vec<String> {
    for op in stmt.ops.iter().rev() {
        if let database_query::local::QueryOp::Project { fields } = op {
            return fields.iter().map(|field| field.name.clone()).collect();
        }
    }
    if let Some(table) = stmt.read_set.first() {
        if let Some(op) = stmt.ops.first()
            && let database_query::local::QueryOp::Scan { .. } = op
        {
            // `SELECT *` has no projection list; output names come from rows.
            let _ = table;
        }
    }
    Vec::new()
}

fn column_view(stmt: &PreparedStatement, contract: Option<&ResolvedContract>, name: &str) -> ColumnView {
    let source_table = match stmt.ops.first() {
        Some(database_query::local::QueryOp::Scan { table }) => Some(table.as_str()),
        Some(database_query::local::QueryOp::Get { table, .. }) => Some(table.as_str()),
        _ => stmt.read_set.first().map(String::as_str),
    };
    let table = source_table.and_then(|table| {
        contract?.types.iter().find(|item| {
            item.kind == TypeContractKind::Table
                && (item.canonical_path.last().map(String::as_str) == Some(table)
                    || item.canonical_path.join("::") == table)
        })
    });
    let field = table.and_then(|table| table.fields.iter().find(|field| field.canonical_name == name));
    ColumnView {
        name: name.to_owned(),
        table_type_id: table.map(|table| table.type_id),
        field_id: field.map(|field| field.field_id),
        ty: field.map(|field| type_expression(&field.canonical_type)),
    }
}
