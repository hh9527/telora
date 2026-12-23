//! Explicit source interfaces. Invalid interfaces remain inspectable but cannot seal.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeclarationContractState {
    Missing,
    Incomplete(HirId),
    Unresolved,
    Complete(TypeId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarationContract {
    pub symbol: SymbolId,
    pub declaration: HirId,
    pub annotation: Option<HirId>,
    pub exports: Vec<SymbolId>,
    pub state: DeclarationContractState,
}

impl Mir {
    fn contract_hole(
        &self,
        annotation: HirId,
        no_hole: &mut [bool],
        seen_stamp: &mut [u32],
        stamp: &mut u32,
        visited: &mut Vec<HirId>,
    ) -> Option<HirId> {
        *stamp = stamp.wrapping_add(1);
        if *stamp == 0 {
            seen_stamp.fill(0);
            *stamp = 1;
        }
        visited.clear();
        let mut pending = vec![annotation];
        while let Some(node) = pending.pop() {
            if no_hole[node.index()] || seen_stamp[node.index()] == *stamp {
                continue;
            }
            seen_stamp[node.index()] = *stamp;
            visited.push(node);
            let syntax = &self.hir[node.index()];
            if matches!(syntax.kind, HirKind::InferredTypeArgument) {
                return Some(node);
            }
            pending.extend(syntax.children.iter().map(|edge| edge.node));
            // An alias must not hide an interface hole in its definition.
            if let Some(slot) = syntax.resolution
                && let ResolveState::Bound(symbol) = self.resolve_slots[slot.index()]
                && self.symbols[symbol.index()].kind == SymbolKind::Declaration(BindingKind::Type)
            {
                pending.extend(
                    self.symbols[symbol.index()]
                        .declarations
                        .iter()
                        .flat_map(|node| {
                            self.hir[node.index()]
                                .children
                                .iter()
                                .filter(|edge| edge.role == Role::Value)
                                .map(|edge| edge.node)
                        }),
                );
            }
        }
        for &node in visited.iter() {
            no_hole[node.index()] = true;
        }
        None
    }

    fn declaration_contract_image(&self) -> Vec<DeclarationContract> {
        let mut declarations = BTreeMap::<SymbolId, Vec<SymbolId>>::new();
        for (index, definition) in self.symbols.iter().enumerate() {
            let Some(module) = definition.module else {
                continue;
            };
            if definition.scope != self.module_scopes[module.index()]
                || !matches!(
                    definition.kind,
                    SymbolKind::Declaration(
                        BindingKind::Def
                            | BindingKind::Let
                            | BindingKind::Native
                            | BindingKind::Decl
                    )
                )
            {
                continue;
            }
            // Member imports reuse the selected type-domain identity. They are
            // lowered as Def, but are not ordinary source value declarations.
            if definition.declarations.iter().all(|node| {
                matches!(
                    self.hir[node.index()].kind,
                    HirKind::Binding {
                        kind: BindingKind::Def,
                        imported: Some(_),
                        ..
                    }
                )
            }) {
                continue;
            }
            declarations.insert(SymbolId(index as u32), Vec::new());
        }
        for &export in self.exports.iter().flatten() {
            let ResolveState::Bound(symbol) = self.symbols[export.index()].resolution else {
                continue;
            };
            if let Some(exports) = declarations.get_mut(&symbol) {
                exports.push(export);
            }
        }
        let mut no_hole = vec![false; self.hir.len()];
        let mut seen_stamp = vec![0u32; self.hir.len()];
        let mut stamp = 0u32;
        let mut visited = Vec::new();
        declarations
            .into_iter()
            .filter_map(|(symbol, exports)| {
                let declaration = *self.symbols[symbol.index()].declarations.last()?;
                let annotation =
                    self.symbols[symbol.index()]
                        .declarations
                        .iter()
                        .find_map(|declaration| {
                            self.hir[declaration.index()]
                                .children
                                .iter()
                                .find(|edge| edge.role == Role::Annotation)
                                .map(|edge| edge.node)
                        });
                let state = match annotation {
                    None => DeclarationContractState::Missing,
                    Some(annotation) => match self.contract_hole(
                        annotation,
                        &mut no_hole,
                        &mut seen_stamp,
                        &mut stamp,
                        &mut visited,
                    ) {
                        Some(hole) => DeclarationContractState::Incomplete(hole),
                        None => match self
                            .symbol_types
                            .get(symbol.index())
                            .and_then(|slot| self.ty_slots.get(slot.index()))
                        {
                            Some(TypeState::Known(ty))
                                if self.declaration_contract_ready.get(symbol.index())
                                    == Some(&true) =>
                            {
                                DeclarationContractState::Complete(*ty)
                            }
                            _ => DeclarationContractState::Unresolved,
                        },
                    },
                };
                Some(DeclarationContract {
                    symbol,
                    declaration,
                    annotation,
                    exports,
                    state,
                })
            })
            .collect()
    }

    pub(crate) fn build_declaration_contracts(&mut self) {
        self.declaration_contracts = self.declaration_contract_image();
        for contract in &self.declaration_contracts {
            let diagnostic = match contract.state {
                DeclarationContractState::Missing => Diagnostic::error(
                    "top-level value requires an explicit complete type annotation",
                    self.hir[contract.declaration.index()].location,
                ),
                DeclarationContractState::Incomplete(hole) => Diagnostic::error(
                    "top-level type contract cannot contain an inference hole",
                    self.hir[hole.index()].location,
                ),
                // Name/type errors already retain their original diagnostic.
                _ => continue,
            };
            self.diagnostics.push(diagnostic);
        }
    }

    pub(crate) fn validate_declaration_contracts(&self) -> bool {
        self.declaration_contracts == self.declaration_contract_image()
            && self
                .declaration_contracts
                .iter()
                .all(|contract| matches!(contract.state, DeclarationContractState::Complete(_)))
    }
}
