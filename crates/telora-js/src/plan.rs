//! Execution plan and MIR inspection helpers for JS codegen.
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{
    ExecutionRoot, GenericInstanceId, HirId, HirKind, MemberSelection, Mir, ResolveState, Role,
    SealedExecutable, SymbolId, TypeId, TypeState, ValueMaterialization,
};
use telora_core::syntax::kinds::BindingKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct JsKey {
    pub node: HirId,
    pub instance: Option<GenericInstanceId>,
}

impl JsKey {
    pub fn ty(self, mir: &Mir, node: HirId) -> Result<TypeId, String> {
        if let Some(instance) = self.instance {
            return mir.generic_instances[instance.index()]
                .ty(node)
                .ok_or_else(|| format!("telora-js: instance lacks sealed type for {node:?}"));
        }
        match mir.ty_slots[node.index()] {
            TypeState::Known(ty) => Ok(ty),
            _ => Err(format!("telora-js: node {node:?} has no sealed type")),
        }
    }

    pub fn effective_ty(self, mir: &Mir, node: HirId) -> Result<TypeId, String> {
        if let Some(slot) = mir.value_adjustments[node.index()] {
            return match self.instance {
                Some(id) => mir.generic_instances[id.index()]
                    .adjustment(node)
                    .ok_or_else(|| "telora-js: missing sealed adjustment".into()),
                None => match mir.ty_slots[slot.index()] {
                    TypeState::Known(ty) => Ok(ty),
                    _ => Err("telora-js: unsealed adjustment".into()),
                },
            };
        }
        self.ty(mir, node)
    }

    pub fn reference(self, mir: &Mir, node: HirId) -> Option<GenericInstanceId> {
        match self.instance {
            Some(instance) => mir.generic_instances[instance.index()].reference(node),
            None => mir.generic_references[node.index()].and_then(|r| r.instance()),
        }
    }

    pub fn implementation(self, mir: &Mir, node: HirId) -> Option<GenericInstanceId> {
        self.instance
            .and_then(|id| mir.generic_instances[id.index()].implementation(node))
            .or(mir.implementation_instances[node.index()])
    }
}

pub fn native_identity(mir: &Mir, node: HirId) -> Option<(u32, &str)> {
    if !matches!(
        mir.hir[node.index()].kind,
        HirKind::Binding {
            kind: BindingKind::Native,
            ..
        }
    ) {
        return None;
    }
    let symbol = &mir.symbols[mir.hir_symbols[node.index()]?.index()];
    Some((
        mir.modules[symbol.module?.index()].native.as_ref()?.id,
        &symbol.name,
    ))
}

pub fn enum_selection(mir: &Mir, node: HirId) -> Option<MemberSelection> {
    mir.value_materializations[node.index()].map(|fact| match fact {
        ValueMaterialization::Boolean(v) => MemberSelection::Boolean(v),
        ValueMaterialization::EnumVariant { index } => MemberSelection::EnumVariant { index },
        ValueMaterialization::NewtypeConstructor => MemberSelection::NewtypeConstructor,
    })
}

pub fn child(mir: &Mir, node: HirId, role: Role) -> Result<HirId, String> {
    mir.hir[node.index()]
        .children
        .iter()
        .find(|e| e.role == role)
        .map(|e| e.node)
        .ok_or_else(|| format!("telora-js: missing {role:?} child at {node:?}"))
}

pub fn children_with_role(mir: &Mir, node: HirId, role: Role) -> Vec<HirId> {
    mir.hir[node.index()]
        .children
        .iter()
        .filter(|e| e.role == role)
        .map(|e| e.node)
        .collect()
}

pub fn symbol(mir: &Mir, node: HirId) -> Result<SymbolId, String> {
    let slot = mir.hir[node.index()]
        .resolution
        .ok_or("telora-js: missing reference slot")?;
    match mir.resolve_slots[slot.index()] {
        ResolveState::Bound(symbol) => Ok(symbol),
        _ => Err("telora-js: executable reference is not resolved".into()),
    }
}

pub struct JsPlan {
    pub roots: Vec<(String, JsKey)>,
    pub globals: BTreeMap<SymbolId, JsKey>,
    pub instances: BTreeMap<GenericInstanceId, JsKey>,
    pub local_instances: BTreeSet<GenericInstanceId>,
    pub checks: BTreeMap<usize, JsKey>,
}

impl JsPlan {
    pub fn from_exports(exports: &[(&str, &SealedExecutable<'_>)]) -> Result<Self, String> {
        if exports.is_empty() {
            return Err("telora-js: expected at least one export".into());
        }
        let mir = exports[0].1.sealed_mir().mir();
        let mut seen_names = BTreeSet::new();
        let mut roots = Vec::with_capacity(exports.len());
        let mut globals = BTreeMap::new();
        let mut instances = BTreeMap::new();
        let mut local_instances = BTreeSet::new();
        let mut checks = BTreeMap::new();

        for &(export_name, executable) in exports {
            if !std::ptr::eq(executable.sealed_mir().mir(), mir) {
                return Err("telora-js: all bundled exports must belong to the same MIR".into());
            }
            if !seen_names.insert(export_name) {
                return Err(format!("telora-js: duplicate export `{export_name}`"));
            }
            roots.push((
                export_name.to_owned(),
                JsKey {
                    node: executable.root(),
                    instance: None,
                },
            ));

            for &sym in executable.globals() {
                if !mir.symbol_generics[sym.index()].is_empty() {
                    continue;
                }
                let node = *mir.symbols[sym.index()]
                    .declarations
                    .last()
                    .ok_or("telora-js: missing global declaration")?;
                if executable
                    .closure()
                    .nodes()
                    .binary_search(&ExecutionRoot {
                        node,
                        instance: None,
                    })
                    .is_err()
                {
                    continue;
                }
                globals.insert(
                    sym,
                    JsKey {
                        node,
                        instance: None,
                    },
                );
            }

            for &instance in executable.instances() {
                let sym = mir.generic_instances[instance.index()].symbol;
                let node = *mir.symbols[sym.index()]
                    .declarations
                    .last()
                    .ok_or("telora-js: missing instance declaration")?;
                let key = JsKey {
                    node,
                    instance: Some(instance),
                };
                instances.insert(instance, key);
                if !executable.globals().contains(&sym) {
                    local_instances.insert(instance);
                }
            }

            for &index in executable.checks() {
                let check = &mir.construction_checks[index];
                let key = JsKey {
                    node: check.checker,
                    instance: check.instance,
                };
                if !check.concrete || key.ty(mir, key.node)? != check.signature {
                    return Err("telora-js: checker signature is not sealed".into());
                }
                checks.insert(index, key);
            }
        }

        Ok(Self {
            roots,
            globals,
            instances,
            local_instances,
            checks,
        })
    }
}
