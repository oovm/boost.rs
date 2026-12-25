use std::{collections::{BTreeMap, BTreeSet}, ops::Deref};

use compiler_types::compiler_input::MemberSelector;

use crate::compiler::{hir::type_relation::TypeRelationContext, types::Identifier};

use super::diagnostics::{OverloadCandidate, OverloadDomain};

/// Lookup keys only narrow the pool. Call resolution still proves visibility,
/// ownership and applicability against each declaration in the original order.
pub(super) struct OverloadCandidateIndex {
    candidates: Vec<OverloadCandidate>,
    by_terminal_name: BTreeMap<Identifier, Vec<usize>>,
    by_member_name: BTreeMap<String, Vec<usize>>,
    by_operator: BTreeMap<MemberSelector, Vec<usize>>,
    by_symbol: BTreeMap<Vec<Identifier>, Vec<usize>>,
    by_declaration: BTreeMap<compiler_types::ItemId, usize>,
}

impl OverloadCandidateIndex {
    pub(super) fn new(candidates: Vec<OverloadCandidate>) -> Self {
        let mut index = Self { candidates, by_terminal_name: BTreeMap::new(), by_member_name: BTreeMap::new(), by_operator: BTreeMap::new(), by_symbol: BTreeMap::new(), by_declaration: BTreeMap::new() };
        for (position, candidate) in index.candidates.iter().enumerate() {
            let parts = candidate.symbol.parts();
            if let Some(name) = parts.last() {
                index.by_terminal_name.entry(name.clone()).or_default().push(position);
            }
            // Owned constructors use the first path segment as the variant.
            if candidate.domain == OverloadDomain::Constructor && candidate.owner.is_some()
                && let Some(name) = parts.first().filter(|first| Some(*first) != parts.last())
            {
                index.by_terminal_name.entry(name.clone()).or_default().push(position);
            }
            if candidate.domain == OverloadDomain::Function && super::call_resolver::candidate_has_receiver_parameter(candidate)
                && (parts.len() == 1 || (parts.len() == 2 && candidate.trait_owner.is_some()))
            {
                let selector = super::symbol_match::candidate_member_selector(candidate);
                index.by_member_name.entry(selector.named_selection_key().to_owned()).or_default().push(position);
                if selector.is_operator() {
                    index.by_operator.entry(selector).or_default().push(position);
                }
            }
            index.by_symbol.entry(parts.to_vec()).or_default().push(position);
            if let Some(declaration) = candidate.declaration {
                index.by_declaration.entry(declaration).or_insert(position);
            }
        }
        index
    }

    pub(super) fn named(&self, name: &Identifier, relations: &TypeRelationContext) -> impl Iterator<Item = &OverloadCandidate> {
        let terminal = self.by_terminal_name.get(name).map(Vec::as_slice).unwrap_or_default();
        let aliases = relations.explicit_import_paths(name).filter(|path| path.last() != Some(name));
        let mut extra = aliases.flat_map(|path| self.by_symbol.get(path).into_iter().flatten().copied()).peekable();
        let positions = if extra.peek().is_some() {
            Some(terminal.iter().copied().chain(extra).collect::<BTreeSet<_>>())
        } else {
            None
        };
        let terminal = if positions.is_some() { &[][..] } else { terminal };
        terminal.iter().copied().chain(positions.into_iter().flatten()).map(|position| &self.candidates[position])
    }

    pub(super) fn terminal(&self, name: &Identifier) -> impl Iterator<Item = &OverloadCandidate> {
        self.by_terminal_name.get(name).into_iter().flatten().map(|&position| &self.candidates[position])
    }

    pub(super) fn members(&self, selector: &MemberSelector) -> impl Iterator<Item = &OverloadCandidate> {
        let positions = if selector.is_operator() {
            self.by_operator.get(selector)
        } else {
            self.by_member_name.get(selector.named_selection_key())
        };
        positions.into_iter().flatten().map(|&position| &self.candidates[position])
    }

    pub(super) fn declaration(&self, declaration: compiler_types::ItemId) -> Option<&OverloadCandidate> {
        self.by_declaration.get(&declaration).map(|&position| &self.candidates[position])
    }
}

impl Deref for OverloadCandidateIndex {
    type Target = [OverloadCandidate];

    fn deref(&self) -> &Self::Target {
        &self.candidates
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::types::{NamePath, hir::{HirImport, HirModule, ValkyrieType}};
    use super::super::diagnostics::OverloadMatchKind;

    #[test]
    fn lookup_merges_explicit_aliases_and_terminal_matches_in_declaration_order() {
        let path = |parts: &[&str]| NamePath::new(parts.iter().map(|part| Identifier::new(part)).collect());
        let name = Identifier::new("local");
        let module = HirModule {
            primary_imports: vec![HirImport { primary: true, path: path(&["library", "original"]), alias: Some(name.clone()), bindings: vec![], glob: false }],
            ..HirModule::default()
        };
        let relations = TypeRelationContext::from_module(&module);
        let symbols = [path(&["library", "original"]), path(&["outside", "original"]), path(&["application", "local"]), path(&["library", "original"])];
        let make_candidate = |symbol| OverloadCandidate::new(symbol, OverloadDomain::Function, vec![], ValkyrieType::Unit, OverloadMatchKind::NominalExact);
        let index = OverloadCandidateIndex::new(symbols.iter().cloned().map(make_candidate).collect());
        let found = index.named(&name, &relations).map(|candidate| &candidate.symbol).collect::<Vec<_>>();
        assert_eq!(found, [&symbols[0], &symbols[2], &symbols[3]]);
    }
}
