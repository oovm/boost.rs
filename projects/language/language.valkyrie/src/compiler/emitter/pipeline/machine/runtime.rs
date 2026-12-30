//! Resolve runtime exports once per image, before lowering any call site.

use std::collections::BTreeMap;

use compiler_emitter::emitter_backend_machine::{X64ProgramFunction, object_runtime, select_unique_target};
use compiler_types::{ItemInstanceId, StorageKind};

use super::operator::x86_64_operator_target;
use super::super::lane::LaneContext;
use crate::compiler::valkyrie_mir::linked::NominalValueSemantics;
use crate::compiler::valkyrie_mir::types::SemanticType;

pub(super) fn link(
    ctx: &LaneContext,
    names: &mut BTreeMap<ItemInstanceId, String>,
) -> Result<Vec<X64ProgramFunction>, String> {
    link_except_window_operations(ctx, names, &super::byte_window::VerifiedWindowOperations::new())
}

pub(super) fn link_except_window_operations(
    ctx: &LaneContext,
    names: &mut BTreeMap<ItemInstanceId, String>,
    reads: &super::byte_window::VerifiedWindowOperations,
) -> Result<Vec<X64ProgramFunction>, String> {
    let mut functions = Vec::new();
    let mut shared = None;
    for (&instance, import) in ctx.imports() {
        if reads.contains_key(&instance) { continue; }
        if !import.links.iter().any(|link| link.matches_host_platform("runtime")) {
            continue;
        }
        let (link, _) = select_unique_target(&import.links, |link| {
            (link.matches_host_platform("runtime") || link.matches_host_platform("c") || x86_64_operator_target(link).is_some()).then_some(())
        })?
        .ok_or("unresolved native runtime import")?;
        let [abi, export] = link.locator_segments() else { return Err("invalid runtime import".into()) };
        if abi != object_runtime::ABI || export != object_runtime::SAME_OBJECT {
            return Err(format!("unresolved runtime export: {link}"));
        }
        let program = ctx.linked();
        let signature = program.imports.get(&import.index).ok_or("missing linked runtime signature")?;
        let [left, right] = signature.parameter_types.as_slice() else { return Err("expected two object references".into()) };
        let layout = program.aggregate_layout_by_type.get(left).and_then(|id| program.aggregate_layouts.layout(*id));
        if left != right || !matches!(import.return_type, SemanticType::Boolean)
            || !program.nominal_instances.values().any(|item| item.ty == *left && item.semantics == NominalValueSemantics::Reference)
            || !layout.is_some_and(|item| item.storage == StorageKind::Reference)
        {
            return Err(format!("{link} requires two references of one class and a boolean result"));
        }
        // Physical ABI is identical across verified class instances. The
        // linker symbol is private and is never used to identify a declaration.
        let name = shared.get_or_insert_with(|| {
            let mut name = String::from("__object_same");
            while names.values().any(|symbol| symbol == &name) { name.push('_'); }
            functions.push(object_runtime::same_object(name.clone()));
            name
        });
        if names.insert(instance, name.clone()).is_some() {
            return Err("runtime import also has an image definition".into());
        }
    }
    Ok(functions)
}
