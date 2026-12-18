//! Read-only rendering of the evidence available when a conflict is produced.
//! This never normalizes slots or reconstructs runtime type descriptors.
use super::*;

#[derive(Clone, Copy)]
enum Reference {
    Slot(TypeSlotId),
    Known(TypeId),
}

impl Solver<'_> {
    pub(super) fn diagnose_pending_constraints(&mut self) {
        let mut reported = self
            .mir
            .diagnostics
            .iter()
            .flat_map(|diagnostic| diagnostic.locs.first().copied())
            .collect::<BTreeSet<_>>();
        for task in &self.tasks {
            let (node, operand, message) = match task {
                Task::Numeric { node, operand } => (
                    *node,
                    *operand,
                    "cannot infer numeric operand type (Int or Float required)".to_string(),
                ),
                Task::Not { node, operand } => (
                    *node,
                    *operand,
                    "cannot infer ! operand type (Int or Bool required)".to_string(),
                ),
                Task::Ordered { node, operand } => (
                    *node,
                    *operand,
                    "cannot infer ordered comparison operand type (Int, Float, or String required)"
                        .to_string(),
                ),
                Task::Member {
                    node,
                    receiver,
                    name,
                } => (
                    *node,
                    *receiver,
                    format!("cannot infer receiver type for field {name:?}"),
                ),
                _ => continue,
            };
            if self.mir.ty_slots[self.root(operand).index()] != TypeState::Unknown {
                continue;
            }
            let location = self.mir.hir[node.index()].location;
            if reported.insert(location) {
                self.mir
                    .diagnostics
                    .push(Diagnostic::error(message, location));
            }
        }
    }

    pub(super) fn diagnostic_type(&self, slot: TypeSlotId) -> String {
        self.render_evidence(Reference::Slot(slot), 0, &mut 128)
    }

    pub(super) fn diagnostic_resolved_type(&self, ty: TypeId) -> String {
        self.render_evidence(Reference::Known(ty), 0, &mut 128)
    }

    pub(super) fn diagnostic_bound(&self, slot: TypeSlotId) -> String {
        if let Some(ty) = self.known(slot).and_then(|ty| self.meta_type(ty)) {
            self.render_evidence(Reference::Known(ty), 0, &mut 128)
        } else {
            self.diagnostic_type(slot)
        }
    }

    fn render_evidence(&self, reference: Reference, depth: usize, budget: &mut usize) -> String {
        if *budget == 0 {
            return "…".into();
        }
        *budget -= 1;
        if depth >= 32 {
            return "…".into();
        }
        match reference {
            Reference::Slot(slot) => match self.mir.ty_slots[self.root(slot).index()] {
                TypeState::Structure(id) => {
                    let term = &self.mir.type_terms[id.index()];
                    self.render_shape(
                        &term.constructor,
                        term.arguments.iter().copied().map(Reference::Slot),
                        depth,
                        budget,
                    )
                }
                TypeState::Known(id) => self.render_evidence(Reference::Known(id), depth, budget),
                TypeState::Unknown => "?".into(),
                TypeState::Conflicted(_) => "<conflicted>".into(),
                TypeState::ProxyTo(_) => unreachable!("root follows proxies"),
            },
            Reference::Known(id) => {
                let ty = &self.mir.types[id.index()];
                self.render_shape(
                    &ty.constructor,
                    ty.arguments.iter().copied().map(Reference::Known),
                    depth,
                    budget,
                )
            }
        }
    }

    fn render_shape(
        &self,
        constructor: &TypeConstructor,
        children: impl Iterator<Item = Reference>,
        depth: usize,
        budget: &mut usize,
    ) -> String {
        let mut args = vec![];
        for child in children {
            if *budget == 0 {
                args.push("…".into());
                break;
            }
            args.push(self.render_evidence(child, depth + 1, budget));
        }
        match constructor {
            TypeConstructor::Tuple | TypeConstructor::TupleLiteral => format!(
                "({}{})",
                args.join(", "),
                if args.len() == 1 { "," } else { "" }
            ),
            TypeConstructor::Record(names) => format!(
                "{{{}}}",
                names
                    .iter()
                    .zip(&args)
                    .map(|(name, ty)| format!("{name}: {ty}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            TypeConstructor::Function => match args.split_last() {
                Some((result, parameters)) => format!("Fn({}) -> {result}", parameters.join(", ")),
                None => "Fn(?) -> ?".into(),
            },
            TypeConstructor::Meta | TypeConstructor::TypeOf => {
                format!("TypeOf({})", args.join(", "))
            }
            TypeConstructor::Nominal(symbol) | TypeConstructor::Parameter(symbol) => {
                let name = &self.mir.symbols[symbol.index()].name;
                if args.is_empty() {
                    name.clone()
                } else {
                    format!("{name}({})", args.join(", "))
                }
            }
            TypeConstructor::Namespace(module) => {
                format!("module {}", self.mir.modules[module.index()].name)
            }
            TypeConstructor::Native(native) => {
                format!("opaque(native:{}#{})", native.module, native.slot)
            }
            TypeConstructor::TypeFunction(function) => format!("type constructor {function:?}"),
            TypeConstructor::StagedTypeFn(id) => self
                .mir
                .type_fns
                .get(id.index())
                .map(|spec| format!("type function {}", self.mir.symbols[spec.symbol.index()].name))
                .unwrap_or_else(|| format!("staged type fn #{id:?}")),
            TypeConstructor::StagedFn(id) => self
                .mir
                .staged_fns
                .get(id.index())
                .map(|spec| format!("staged fn {}", self.mir.symbols[spec.symbol.index()].name))
                .unwrap_or_else(|| format!("staged fn #{id:?}")),
            TypeConstructor::TypeIndex(id) => self
                .mir
                .type_indices
                .get(id.index())
                .map(|idx| format!("#{}", idx.canonical_json))
                .unwrap_or_else(|| format!("#{id:?}")),
            TypeConstructor::ArrayLiteral => {
                args.dedup();
                format!(
                    "Array<{}>",
                    if args.is_empty() {
                        "?".into()
                    } else {
                        args.join(", ")
                    }
                )
            }
            other if args.is_empty() => format!("{other:?}"),
            other => format!("{other:?}<{}>", args.join(", ")),
        }
    }
}
