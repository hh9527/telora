//! Third MIR pass. All constraints use syntax slots and resolved SymbolIds.
use crate::mir::*;
use crate::source::{Diagnostic, Location};
use crate::syntax::kinds::{BinaryOperator, BindingKind, BlameAction, UnaryOperator};
use std::collections::BTreeSet;

mod abi;
mod alias_cycles;
mod arena;
mod auto_impl;
mod constraints;
mod construction_origins;
mod contract_sources;
mod contracts;
mod definitions;
mod diagnostics;
mod evidence;
mod expansion_limits;
mod family_cycles;
mod generalization;
mod instances;
mod layouts;
mod materializations;
mod members;
mod metadata_joins;
mod method_index;
mod parse_adapters;
mod patterns;
mod propagation;
mod properties;
mod static_data;
mod quote;
mod record_operations;
mod sequence_spreads;
mod staged_fn;
#[cfg(test)]
mod tests;
mod type_facets;
mod type_fn;

enum Task {
    TypeFacet {
        node: HirId,
        source: TypeSlotId,
    },
    ValueEqual {
        node: HirId,
        left: TypeSlotId,
        right: TypeSlotId,
    },
    Ordered {
        node: HirId,
        operand: TypeSlotId,
    },
    Reference {
        node: HirId,
        symbol: SymbolId,
    },
    TypeApply {
        node: HirId,
    },
    Propagate {
        node: HirId,
    },
    PropagationBottom {
        body: HirId,
        success: TypeSlotId,
    },
    TupleSpread {
        node: HirId,
    },
    RecordSpread {
        node: HirId,
    },
    StructUpdate {
        node: HirId,
        left: TypeSlotId,
        right: TypeSlotId,
    },
    FieldProjection {
        node: HirId,
        receiver: TypeSlotId,
    },
    ShapeEqual {
        left: TypeSlotId,
        right: TypeSlotId,
        location: Option<Location>,
        origin: Option<HirId>,
    },
    Unchecked {
        node: HirId,
        argument: TypeSlotId,
    },
    RefineInstance {
        origin: Option<HirId>,
        source: TypeSlotId,
        target: TypeSlotId,
        arguments: Vec<(SymbolId, TypeSlotId)>,
        location: Option<Location>,
        constructor: TypeConstructor,
    },
    BoundContext {
        node: HirId,
        subject: TypeSlotId,
        bound: TypeSlotId,
    },
    DiagnosticInput {
        node: HirId,
        input: TypeSlotId,
    },
    Instantiate {
        origin: Option<HirId>,
        source: TypeSlotId,
        target: TypeSlotId,
        arguments: Vec<(SymbolId, TypeSlotId)>,
        location: Option<Location>,
    },
    Call {
        node: HirId,
        callee: TypeSlotId,
        arguments: Vec<TypeSlotId>,
    },
    Join {
        node: HirId,
        values: Vec<TypeSlotId>,
    },
    Block {
        node: HirId,
        statements: Vec<TypeSlotId>,
        result: TypeSlotId,
    },
    Projection {
        node: HirId,
        receiver: TypeSlotId,
        index: Option<usize>,
    },
    ConstructorPattern {
        node: HirId,
        constructor: TypeSlotId,
        payload: Option<TypeSlotId>,
    },
    Fit {
        node: HirId,
        expected: TypeSlotId,
        actual: TypeSlotId,
        contract: Option<HirId>,
    },
    Tuple {
        node: HirId,
        items: Vec<TypeSlotId>,
    },
    Member {
        node: HirId,
        receiver: TypeSlotId,
        name: String,
    },
    Not {
        node: HirId,
        operand: TypeSlotId,
    },
    Numeric {
        node: HirId,
        operand: TypeSlotId,
    },
}
struct Solver<'a> {
    mir: &'a mut Mir,
    revision: usize,
    constraint_origin: Option<HirId>,
    constraint_contract: Option<HirId>,
    /// Expected contracts attached to syntax uses, never canonical type roots.
    contract_uses: Vec<Vec<HirId>>,
    annotation_sources: Vec<Option<HirId>>,
    /// Skeletons established from declarations before any value evidence.
    /// Kept on union representatives; inferred structures are not contracts.
    contract_slots: Vec<bool>,
    tasks: Vec<Task>,
    nominal_index: Vec<Option<usize>>,
    nominal_owner: Vec<Option<SymbolId>>,
    return_slots: Vec<Option<TypeSlotId>>,
    pending_blocks: Vec<bool>,
    /// Instance slots still waiting for their source constructor evidence.
    pending_instances: BTreeSet<TypeSlotId>,
    /// Union-find root flag for slots determined by a type-position call.
    type_result_slots: Vec<bool>,
    /// Union-find root count of slots present in `pending_instances`.
    pending_instance_counts: Vec<u32>,
    /// Per-HIR-node flag for nodes with an active `Task::Reference`.
    pending_references: Vec<bool>,
    evidence_indices: std::collections::BTreeMap<(TypeId, TypeId), usize>,
    evidence_cursor: usize,
    type_depths: Vec<usize>,
    expansion_exhausted: bool,
    options: crate::CompilerOptions,
    value_spreads: Vec<bool>,
    administrative: Vec<bool>,
    scheme_references: Vec<bool>,
    type_uses: Vec<bool>,
    builtin_type_decorators: Vec<bool>,
    builtin_decorator_arg_types: Vec<Option<TypeSlotId>>,
    regex_parser_declarations: Vec<(TypeSlotId, HirId, HirId)>,
    check_declarations: Vec<(TypeSlotId, PropertySite, HirId)>,
    expanded_auto_impls: BTreeSet<(String, String)>,
    auto_impl_decorators: Vec<bool>,
    auto_impl_attr_uses: Vec<Option<usize>>,
    auto_impl_attr_params: Vec<Vec<TypeSlotId>>,
    inherent_impl_slots: Vec<method_index::InherentImplSlot>,
    trait_member_receiver_slots: std::collections::BTreeMap<(SymbolId, String), bool>,
    trait_impl_slots: Vec<method_index::TraitImplSlot>,
    inherent_member_impl_param_count: std::collections::BTreeMap<SymbolId, (usize, String)>,
    type_fn_evaluator: Option<&'a mut dyn crate::mir::TypeFnEvaluator>,
    type_fn_memo: std::collections::BTreeMap<String, crate::mir::MetaTypeData>,
    staged_fn_memo: std::collections::BTreeMap<String, crate::mir::MetaStagedCallOutput>,
    pending_staged_calls: Vec<staged_fn::PendingStagedCall>,
    computed_record_slots: Vec<TypeSlotId>,
    type_fn_decorators: Vec<bool>,
    quote_splice_nodes: Vec<HirId>,
    bottom_candidates: Vec<TypeSlotId>,
    literal_bottom_candidates: Vec<TypeSlotId>,
    generalizations: Vec<Option<generalization::Candidate>>,
    /// A Function's parameter/result slots belong to the value domain. This
    /// evidence lets calls constrain unknown value slots without guessing that
    /// an unresolved type-level callee is an ordinary function.
    /// Reusable stamp buffer and epoch for cycle checks in `Solver::occurs`.
    occurs_stamp: Vec<u32>,
    occurs_epoch: u32,
    value_slots: Vec<bool>,
}

pub fn resolve(mir: &mut Mir) {
    resolve_with_options(mir, crate::CompilerOptions::default());
}

pub fn resolve_with_options(mir: &mut Mir, options: crate::CompilerOptions) {
    resolve_with_expanded(mir, options, &BTreeSet::new());
}

pub fn resolve_with_expanded(
    mir: &mut Mir,
    options: crate::CompilerOptions,
    expanded_auto_impls: &BTreeSet<(String, String)>,
) {
    resolve_with_hooks(mir, options, expanded_auto_impls, None);
}

pub fn resolve_with_hooks<'a>(
    mir: &'a mut Mir,
    options: crate::CompilerOptions,
    expanded_auto_impls: &BTreeSet<(String, String)>,
    type_fn_evaluator: Option<&'a mut dyn crate::mir::TypeFnEvaluator>,
) {
    if let Err(message) = options.validate() {
        mir.diagnostics.push(Diagnostic {
            severity: crate::source::Severity::Error,
            message,
            locs: vec![],
        });
        return;
    }
    assert!(
        mir.symbols_closed,
        "type pass consumes a closed symbol result"
    );
    assert!(
        !mir.types_solved && mir.type_terms.is_empty(),
        "type pass runs once"
    );
    mir.required_types.resize(mir.hir.len(), false);
    mir.member_selections.resize(mir.hir.len(), None);
    mir.type_instances.resize_with(mir.hir.len(), Vec::new);
    let mut solver = Solver::new(mir);
    solver.options = options;
    solver.expanded_auto_impls = expanded_auto_impls.clone();
    solver.type_fn_evaluator = type_fn_evaluator;
    for _ in 0..solver.mir.symbols.len() {
        let slot = solver.fresh();
        solver.mir.symbol_types.push(slot);
    }
    solver.prepare_definitions();
    solver.prepare_type_uses();
    solver.prepare_type_fns();
    solver.prepare_staged_fns();
    solver.prepare_abi_markers();
    solver.prepare_generalization();
    for index in 0..solver.mir.symbols.len() {
        let slot = solver.mir.symbol_types[index];
        let symbol = &solver.mir.symbols[index];
        let declarations = symbol.declarations.clone();
        let kind = symbol.kind;
        let outcome = symbol.resolution.clone();
        for node in declarations {
            solver.equal(slot, node.ty(), Some(solver.mir.hir[node.index()].location));
        }
        match outcome {
            ResolveState::Bound(target)
                if target.index() != index && kind != SymbolKind::Pattern =>
            {
                solver.equal(slot, solver.mir.symbol_types[target.index()], None)
            }
            ResolveState::Conflicted(origin) => {
                solver.inherit_resolve_failure(slot, ResolveFailure::Conflict(origin))
            }
            ResolveState::Unresolved => {
                solver.inherit_resolve_failure(slot, ResolveFailure::Symbol(SymbolId(index as u32)))
            }
            _ => {}
        }
        match kind {
            SymbolKind::Declaration(BindingKind::NativeType) => {
                if let Some(ty) = solver.native_type(SymbolId(index as u32)) {
                    solver.equal(slot, ty, None);
                }
            }
            SymbolKind::Namespace(module) => {
                let ty = solver.structure(TypeConstructor::Namespace(module), vec![]);
                solver.equal(slot, ty, None);
            }
            SymbolKind::TypeParameter => {
                let ty =
                    solver.structure(TypeConstructor::Parameter(SymbolId(index as u32)), vec![]);
                let meta = solver.structure(TypeConstructor::Meta, vec![ty]);
                solver.equal(slot, meta, None);
            }
            _ => {}
        }
    }
    solver.reject_alias_cycles();
    solver.mark_quote_templates_administrative();
    let generated = solver.solve_contracts();
    solver.prepare_auto_impls();
    solver.prepare_properties();
    solver.prepare_method_index();
    for index in 0..solver.mir.hir.len() {
        if !generated[index] {
            solver.generate(HirId(index as u32));
        }
    }
    loop {
        let revision = solver.revision;
        let pending = std::mem::take(&mut solver.tasks);
        for task in pending {
            if let Some(task) = solver.solve_task(task) {
                solver.tasks.push(task);
            }
        }
        if solver.revision == revision {
            if !solver.finish_type_facets()
                && !solver.finish_value_equalities()
                && !solver.finish_literals()
                && !solver.finish_bottoms(false)
                && !solver.finish_unchecked_fits()
                && !solver.generalize_ready()
                && !solver.finish_empty_options()
                && !solver.finish_bottoms(true)
            {
                break;
            }
        }
    }
    solver.finish_unreduced_type_fns();
    solver.finish_unreduced_staged_fns();
    solver.validate_field_projections();
    solver.resolve_constructor_patterns();
    solver.diagnose_pending_constraints();
    solver.finalize();
    solver.finalize_staged_calls();
    solver.populate_computed_record_types();
    solver.finalize_quotes();
    if !solver.check_type_expansion(None) {
        solver.mir.types_solved = true;
        return;
    }
    solver.reject_expanding_families();
    solver.validate_diverging_branches();
    solver.finalize_regex_parsers();
    solver.finalize_checks();
    solver.materialize_layouts();
    solver.prepare_parse_adapters();
    solver.prove_bounds();
    solver.finalize_abi_markers();
    solver.finalize_static_bindings();
    if !solver.check_type_expansion(None) {
        solver.mir.types_solved = true;
        return;
    }
    solver.finalize_callable_adjustments();
    solver.materialize_instances();
    if !solver.check_type_expansion(None) {
        solver.mir.types_solved = true;
        return;
    }
    solver.finalize_value_materializations();
    let construction_inputs = solver.mir.record_construction_inputs();
    for index in 0..solver.mir.hir.len() {
        let node = HirId(index as u32);
        if let TypeState::Known(ty) = solver.mir.ty_slots[index]
            && let Some(message) = solver.mir.value_shape_error(node, ty, &construction_inputs)
        {
            solver
                .mir
                .diagnostics
                .push(Diagnostic::error(message, solver.mir.hir[index].location));
        }
    }
    for instance in &solver.mir.generic_instances {
        for (node, ty) in &instance.types {
            if let Some(message) = solver
                .mir
                .value_shape_error(*node, *ty, &construction_inputs)
            {
                let location = solver.mir.hir[node.index()].location;
                if !solver.mir.diagnostics.iter().any(|diagnostic| {
                    diagnostic.message == message && diagnostic.locs.first() == Some(&location)
                }) {
                    solver
                        .mir
                        .diagnostics
                        .push(Diagnostic::error(message, location));
                }
            }
        }
    }
    solver.validate_patterns();
    solver.mir.build_type_schemes();
    for (index, &publishes_scheme) in solver.scheme_references.iter().enumerate() {
        if !publishes_scheme {
            continue;
        }
        let Some(slot) = solver.mir.hir[index].resolution else {
            continue;
        };
        let ResolveState::Bound(symbol) = solver.mir.resolve_slots[slot.index()] else {
            continue;
        };
        if let Some(scheme) = solver.mir.symbol_schemes[symbol.index()] {
            solver.mir.generic_references[index] =
                Some(GenericReference::Scheme { symbol, scheme });
        }
    }
    solver.mir.build_declaration_contracts();
    solver.mir.types_solved = true;
}

impl Solver<'_> {
    fn new(mir: &mut Mir) -> Solver<'_> {
        mir.value_adjustments.resize(mir.hir.len(), None);
        mir.callable_boundaries.resize(mir.hir.len(), None);
        let mut value_spreads = vec![false; mir.hir.len()];
        for field in &mir.hir {
            if matches!(
                field.kind,
                HirKind::DictField | HirKind::Array | HirKind::Tuple
            ) {
                for edge in &field.children {
                    if matches!(edge.role, Role::Value | Role::Item)
                        && matches!(mir.hir[edge.node.index()].kind, HirKind::Spread)
                    {
                        value_spreads[edge.node.index()] = true;
                    }
                }
            }
        }
        Solver {
            value_spreads,
            nominal_index: vec![None; mir.symbols.len()],
            nominal_owner: vec![None; mir.hir.len()],
            return_slots: vec![None; mir.hir.len()],
            pending_blocks: vec![false; mir.hir.len()],
            pending_instances: BTreeSet::new(),
            type_result_slots: vec![false; mir.hir.len()],
            pending_instance_counts: vec![0; mir.hir.len()],
            pending_references: vec![false; mir.hir.len()],
            evidence_indices: std::collections::BTreeMap::new(),
            evidence_cursor: 0,
            type_depths: vec![],
            expansion_exhausted: false,
            options: crate::CompilerOptions::default(),
            administrative: vec![false; mir.hir.len()],
            scheme_references: vec![false; mir.hir.len()],
            type_uses: vec![false; mir.hir.len()],
            builtin_type_decorators: vec![false; mir.hir.len()],
            builtin_decorator_arg_types: vec![None; mir.hir.len()],
            regex_parser_declarations: vec![],
            check_declarations: vec![],
            expanded_auto_impls: BTreeSet::new(),
            auto_impl_decorators: vec![false; mir.hir.len()],
            auto_impl_attr_uses: vec![None; mir.hir.len()],
            auto_impl_attr_params: vec![],
            inherent_impl_slots: vec![],
            trait_member_receiver_slots: std::collections::BTreeMap::new(),
            trait_impl_slots: vec![],
            inherent_member_impl_param_count: std::collections::BTreeMap::new(),
            type_fn_evaluator: None,
            type_fn_memo: std::collections::BTreeMap::new(),
            staged_fn_memo: std::collections::BTreeMap::new(),
            pending_staged_calls: vec![],
            computed_record_slots: vec![],
            type_fn_decorators: vec![false; mir.hir.len()],
            quote_splice_nodes: vec![],
            bottom_candidates: vec![],
            literal_bottom_candidates: vec![],
            generalizations: vec![],
            occurs_stamp: vec![],
            occurs_epoch: 0,
            value_slots: vec![false; mir.hir.len()],
            contract_slots: vec![false; mir.hir.len()],
            revision: 0,
            constraint_origin: None,
            constraint_contract: None,
            contract_uses: vec![vec![]; mir.hir.len()],
            annotation_sources: Self::annotation_sources(mir),
            mir,
            tasks: vec![],
        }
    }
    fn child(&self, node: HirId, role: Role) -> Option<HirId> {
        self.mir.hir[node.index()]
            .children
            .iter()
            .find(|edge| edge.role == role)
            .map(|edge| edge.node)
    }
    fn children(&self, node: HirId, role: Role) -> Vec<HirId> {
        self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|edge| edge.role == role)
            .map(|edge| edge.node)
            .collect()
    }
    fn same(&mut self, node: HirId, other: TypeSlotId) {
        self.equal(node.ty(), other, Some(self.mir.hir[node.index()].location));
    }
    fn assign(&mut self, node: HirId, constructor: TypeConstructor, arguments: Vec<TypeSlotId>) {
        let ty = self.structure(constructor, arguments);
        self.same(node, ty);
    }
    fn inherit_resolve_failure(&mut self, slot: TypeSlotId, origin: ResolveFailure) {
        let id = self
            .mir
            .type_conflicts
            .iter()
            .position(|conflict| conflict.resolve_origin == Some(origin))
            .map(|id| TypeConflictId(id as u32))
            .unwrap_or_else(|| {
                let id = TypeConflictId(self.mir.type_conflicts.len() as u32);
                self.mir.type_conflicts.push(TypeConflict {
                    origin: None,
                    contracts: vec![],
                    left: slot,
                    right: slot,
                    location: None,
                    message: format!("inherited resolve failure {origin:?}"),
                    resolve_origin: Some(origin),
                    diagnostic: None,
                });
                id
            });
        let root = self.root(slot);
        self.mir.ty_slots[root.index()] = TypeState::Conflicted(id);
    }
    fn generate(&mut self, node: HirId) {
        let previous = self.constraint_origin.replace(node);
        self.generate_inner(node);
        self.constraint_origin = previous;
    }
    fn generate_inner(&mut self, node: HirId) {
        if self.administrative[node.index()] {
            return;
        }
        self.mir.required_types[node.index()] = true;
        if let Some(slot) = self.mir.hir[node.index()].resolution {
            match self.mir.resolve_slots[slot.index()].clone() {
                ResolveState::Bound(symbol) => {
                    let source = &self.mir.symbols[symbol.index()];
                    if self.type_uses[node.index()]
                        && !matches!(
                            source.kind,
                            SymbolKind::Declaration(
                                BindingKind::Type | BindingKind::NativeType | BindingKind::Trait
                            ) | SymbolKind::TypeParameter
                                | SymbolKind::Namespace(_)
                        )
                    {
                        self.conflict(node.ty(), node.ty(), Some(self.mir.hir[node.index()].location),
                            "metadata data cannot become a type; use a type declaration or type parameter".into());
                        return;
                    }
                    if source.native_type.is_some() {
                        // Each occurrence supplies rigid type evidence without
                        // letting a bad annotation poison the intrinsic itself.
                        if let Some(ty) = self.native_type(symbol) {
                            self.same(node, ty);
                        }
                    } else {
                        self.reference_type(node, symbol);
                    }
                    return;
                }
                ResolveState::Conflicted(origin) => {
                    self.inherit_resolve_failure(node.ty(), ResolveFailure::Conflict(origin));
                    return;
                }
                ResolveState::Unresolved => {
                    self.inherit_resolve_failure(node.ty(), ResolveFailure::Reference(slot));
                    return;
                }
                ResolveState::Member { receiver, name } => {
                    let HirKind::Name(name) = &self.mir.hir[name.index()].kind else {
                        unreachable!()
                    };
                    self.tasks.push(Task::Member {
                        node,
                        receiver: receiver.ty(),
                        name: name.clone(),
                    });
                    return;
                }
                ResolveState::Pending => unreachable!("symbol pass is authoritative"),
            }
        }
        match &self.mir.hir[node.index()].kind {
            HirKind::TypeOperation(
                TypeOperation::Struct | TypeOperation::Enum | TypeOperation::Newtype,
            ) => self.type_operation(node),
            HirKind::TypeMember { .. } => {}
            HirKind::TraitAttribute { .. } => {
                if let Some(annotation) = self.child(node, Role::Annotation) {
                    self.generate(annotation);
                    self.same(node, annotation.ty());
                } else {
                    self.mir.required_types[node.index()] = false;
                }
            }
            HirKind::Quote => {
                self.generate_quote(node);
            }
            HirKind::Splice | HirKind::SpliceSpread | HirKind::SpliceField | HirKind::SplicePath(_) => {
                self.mir.diagnostics.push(Diagnostic::error(
                    "`$(...)` splice syntax is only valid inside `quote!(...)`",
                    self.mir.hir[node.index()].location,
                ));
                self.mir.required_types[node.index()] = false;
            }
            HirKind::TypeOperation(
                operation @ (TypeOperation::Function | TypeOperation::Tuple | TypeOperation::Unit),
            ) => {
                let constructor = if *operation == TypeOperation::Function {
                    TypeConstructor::Function
                } else {
                    TypeConstructor::Tuple
                };
                let mut raw = vec![];
                for argument in self.children(node, Role::Argument) {
                    let slot = self.fresh();
                    self.assign(argument, TypeConstructor::Meta, vec![slot]);
                    raw.push(slot);
                }
                let ty = self.structure(constructor, raw);
                self.assign(node, TypeConstructor::Meta, vec![ty]);
            }
            HirKind::TypeOperation(TypeOperation::Record) => {
                let names = self.children(node, Role::Name);
                let args = self.children(node, Role::Argument);
                let mut fields = Vec::with_capacity(args.len());
                for (name_node, arg_node) in names.into_iter().zip(args) {
                    let HirKind::Name(fname) = &self.mir.hir[name_node.index()].kind else {
                        continue;
                    };
                    let fname = fname.clone();
                    let slot = self.fresh();
                    self.assign(arg_node, TypeConstructor::Meta, vec![slot]);
                    fields.push((fname, slot));
                }
                fields.sort_by(|a, b| a.0.cmp(&b.0));
                for pair in fields.windows(2) {
                    if pair[0].0 == pair[1].0 {
                        self.mir.diagnostics.push(Diagnostic::error(
                            format!("duplicate field `{}` in anonymous Record type", pair[0].0),
                            self.mir.hir[node.index()].location,
                        ));
                        self.mir.required_types[node.index()] = false;
                        return;
                    }
                }
                let field_names = fields.iter().map(|(name, _)| name.clone()).collect();
                let field_slots = fields.into_iter().map(|(_, slot)| slot).collect();
                let ty = self.structure(TypeConstructor::Record(field_names), field_slots);
                self.computed_record_slots.push(ty);
                self.assign(node, TypeConstructor::Meta, vec![ty]);
            }
            HirKind::TypeSyntax => {
                let operand = self.child(node, Role::Operand).unwrap();
                self.same(node, operand.ty());
            }
            HirKind::OptionalBound => {
                self.mir.required_types[node.index()] = false;
                self.mir.diagnostics.push(Diagnostic::error(
                    "optional bounds are not supported",
                    self.mir.hir[node.index()].location,
                ));
            }
            HirKind::Int(_) => self.assign(node, TypeConstructor::Int, vec![]),
            HirKind::Float(_) => self.assign(node, TypeConstructor::Float, vec![]),
            HirKind::String(_) => self.assign(node, TypeConstructor::String, vec![]),
            HirKind::Bytes(_) => self.assign(node, TypeConstructor::Bytes, vec![]),
            HirKind::InterpolatedString => self.assign(node, TypeConstructor::String, vec![]),
            HirKind::Unary(operator) => {
                let operator = *operator;
                let operand = self.child(node, Role::Operand).unwrap();
                match operator {
                    UnaryOperator::Not => {
                        self.same(node, operand.ty());
                        self.tasks.push(Task::Not {
                            node,
                            operand: operand.ty(),
                        });
                    }
                    UnaryOperator::LogicalNot => {
                        self.assign(operand, TypeConstructor::Bool, vec![]);
                        self.assign(node, TypeConstructor::Bool, vec![]);
                    }
                    UnaryOperator::BitNot => {
                        self.assign(operand, TypeConstructor::Int, vec![]);
                        self.assign(node, TypeConstructor::Int, vec![]);
                    }
                    UnaryOperator::Negate => {
                        self.same(node, operand.ty());
                        self.tasks.push(Task::Numeric {
                            node,
                            operand: operand.ty(),
                        });
                    }
                }
            }
            HirKind::Index | HirKind::TupleProjection(_) => {
                let index = if let HirKind::TupleProjection(index) = self.mir.hir[node.index()].kind
                {
                    Some(index)
                } else {
                    None
                };
                let receiver = self.child(node, Role::Receiver).unwrap().ty();
                self.tasks.push(Task::Projection {
                    node,
                    receiver,
                    index,
                });
            }
            HirKind::TypeMetadata => {
                let operand = self.child(node, Role::Operand).unwrap();
                let raw = self.fresh();
                self.assign(operand, TypeConstructor::Meta, vec![raw]);
                self.assign(node, TypeConstructor::TypeOf, vec![raw]);
            }
            HirKind::Debug { .. } => {
                let value = self.child(node, Role::Value).unwrap();
                self.same(node, value.ty());
            }
            HirKind::Propagate => self.tasks.push(Task::Propagate { node }),
            HirKind::Return => {
                let value = self.child(node, Role::Value).unwrap();
                if let Some(result) = self.return_slots[node.index()] {
                    self.fit(node, result, value.ty());
                } else {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "return outside a function",
                        self.mir.hir[node.index()].location,
                    ));
                }
                self.assign(node, TypeConstructor::Never, vec![]);
            }
            HirKind::Panic | HirKind::Raise(_) => {
                let action = if let HirKind::Raise(action) = self.mir.hir[node.index()].kind {
                    action
                } else {
                    BlameAction::Fail
                };
                let message = self.child(node, Role::Value).unwrap();
                if matches!(action, BlameAction::Warn | BlameAction::Raise) {
                    self.tasks.push(Task::DiagnosticInput {
                        node,
                        input: message.ty(),
                    });
                } else {
                    self.assign(message, TypeConstructor::String, vec![]);
                }
                match action {
                    BlameAction::Warn => {
                        let payload = self.fresh();
                        self.assign(node, TypeConstructor::Option, vec![payload]);
                    }
                    BlameAction::Build => self.assign(
                        node,
                        TypeConstructor::Native(NativeTypeId::BLAME_ERROR),
                        vec![],
                    ),
                    BlameAction::Raise | BlameAction::Fail => {
                        self.assign(node, TypeConstructor::Never, vec![])
                    }
                }
            }
            HirKind::Missing => self.mir.required_types[node.index()] = false,
            HirKind::Wildcard | HirKind::PatternField => {}
            HirKind::StructPattern => {
                for field in self.children(node, Role::Field) {
                    let name = self.child(field, Role::Name).unwrap();
                    let HirKind::Name(name) = &self.mir.hir[name.index()].kind else {
                        unreachable!()
                    };
                    self.tasks.push(Task::Member {
                        node: field,
                        receiver: node.ty(),
                        name: name.clone(),
                    });
                    let pattern = self.child(field, Role::Pattern).unwrap();
                    self.equal(
                        field.ty(),
                        pattern.ty(),
                        Some(self.mir.hir[field.index()].location),
                    );
                }
            }
            HirKind::TuplePattern => {
                let items = self
                    .children(node, Role::Item)
                    .into_iter()
                    .map(HirId::ty)
                    .collect();
                self.assign(node, TypeConstructor::Tuple, items);
            }
            HirKind::ConstructorPattern => {
                let constructor = self.child(node, Role::Callee).unwrap().ty();
                let payload = self.child(node, Role::Pattern).map(HirId::ty);
                self.tasks.push(Task::ConstructorPattern {
                    node,
                    constructor,
                    payload,
                });
            }
            HirKind::MatchArm { .. } => {
                // The value carries the obligation; the arm is only its
                // structural container, including when that value is missing.
                self.mir.required_types[node.index()] = false;
                if let Some(guard) = self.child(node, Role::Guard) {
                    self.assign(guard, TypeConstructor::Bool, vec![]);
                }
                let value = self.child(node, Role::Value).unwrap();
                self.same(node, value.ty());
            }
            HirKind::Match => {
                let value = self.child(node, Role::Value).unwrap();
                let arms = self.children(node, Role::Arm);
                for &arm in &arms {
                    let pattern = self.child(arm, Role::Pattern).unwrap();
                    self.equal(
                        value.ty(),
                        pattern.ty(),
                        Some(self.mir.hir[pattern.index()].location),
                    );
                }
                self.tasks.push(Task::Join {
                    node,
                    values: arms
                        .into_iter()
                        .map(|arm| self.child(arm, Role::Value).unwrap().ty())
                        .collect(),
                });
            }
            HirKind::IfLet | HirKind::LetElse => {
                let pattern = self.child(node, Role::Pattern).unwrap();
                let value = self.child(node, Role::Value).unwrap();
                self.equal(
                    value.ty(),
                    pattern.ty(),
                    Some(self.mir.hir[pattern.index()].location),
                );
                if matches!(self.mir.hir[node.index()].kind, HirKind::IfLet) {
                    let values = [Role::Then, Role::Else]
                        .into_iter()
                        .map(|r| self.child(node, r).unwrap().ty())
                        .collect();
                    self.tasks.push(Task::Join { node, values });
                } else {
                    let body = self.child(node, Role::Body).unwrap();
                    self.same(node, body.ty());
                }
            }
            HirKind::Tuple => {
                if self.has_sequence_spread(node) {
                    self.tasks.push(Task::TupleSpread { node });
                    return;
                }
                let items = self
                    .children(node, Role::Item)
                    .into_iter()
                    .map(HirId::ty)
                    .collect();
                self.tasks.push(Task::Tuple { node, items });
            }
            HirKind::Array => {
                if self.has_sequence_spread(node) {
                    self.array_spread(node);
                    return;
                }
                let items = self
                    .children(node, Role::Item)
                    .into_iter()
                    .map(HirId::ty)
                    .collect();
                self.assign(node, TypeConstructor::ArrayLiteral, items);
            }
            HirKind::FieldProjection => {
                self.tasks.push(Task::FieldProjection {
                    node,
                    receiver: self.child(node, Role::Receiver).unwrap().ty(),
                });
            }
            HirKind::Spread if self.value_spreads[node.index()] => {
                self.same(node, self.child(node, Role::Operand).unwrap().ty());
            }
            HirKind::Dict => {
                let field_nodes = self.children(node, Role::Field);
                if field_nodes.iter().any(|&field| {
                    matches!(self.mir.hir[field.index()].kind, HirKind::SpliceSpread)
                        || self
                            .child(field, Role::Name)
                            .is_some_and(|n| !matches!(self.mir.hir[n.index()].kind, HirKind::Name(_)))
                }) {
                    self.mir.required_types[node.index()] = false;
                    return;
                }
                if field_nodes
                    .iter()
                    .any(|&field| self.child(field, Role::Name).is_none())
                {
                    self.tasks.push(Task::RecordSpread { node });
                    return;
                }
                let mut fields = vec![];
                for field in field_nodes {
                    let (Some(name), Some(value)) = (
                        self.child(field, Role::Name),
                        self.child(field, Role::Value),
                    ) else {
                        return;
                    };
                    let HirKind::Name(name) = &self.mir.hir[name.index()].kind else {
                        return;
                    };
                    fields.push((name.clone(), value.ty()));
                }
                fields.sort_by(|a, b| a.0.cmp(&b.0));
                self.assign(
                    node,
                    TypeConstructor::Record(fields.iter().map(|(name, _)| name.clone()).collect()),
                    fields.into_iter().map(|(_, slot)| slot).collect(),
                );
            }
            HirKind::Block => {
                if let Some(value) = self.child(node, Role::Result) {
                    self.pending_blocks[node.index()] = true;
                    self.tasks.push(Task::Block {
                        node,
                        statements: self
                            .children(node, Role::Binding)
                            .into_iter()
                            .filter(|binding| {
                                matches!(
                                    self.mir.hir[binding.index()].kind,
                                    HirKind::Binding {
                                        kind: BindingKind::Let
                                            | BindingKind::Def
                                            | BindingKind::Impl,
                                        ..
                                    }
                                )
                            })
                            .filter_map(|binding| self.child(binding, Role::Value))
                            .map(HirId::ty)
                            .collect(),
                        result: value.ty(),
                    });
                } else {
                    // Parser recovery can retain a module container without a
                    // result expression. Its absent result supplies no type
                    // obligation; the original syntax diagnostics remain.
                    self.mir.required_types[node.index()] = false;
                }
            }
            HirKind::DictField => {
                if let Some(value) = self.child(node, Role::Value) {
                    self.same(node, value.ty());
                }
            }
            HirKind::Binding { kind, .. } => {
                if *kind == BindingKind::Export {
                    self.mir.required_types[node.index()] = false;
                    return;
                }
                if !matches!(
                    kind,
                    BindingKind::Import
                        | BindingKind::Decl
                        | BindingKind::Native
                        | BindingKind::NativeType
                        | BindingKind::InherentImpl
                ) {
                    if let Some(value) = self.child(node, Role::Value) {
                        if *kind == BindingKind::Type {
                            // A type declaration names its initializer's identity;
                            // it is not a value conversion waiting in the Fit queue.
                            if !self.is_staged_type_fn_rhs(value) && !self.is_staged_fn_rhs(value) {
                                self.same(node, value.ty());
                            }
                        } else {
                            self.fit(node, node.ty(), value.ty());
                        }
                    }
                }
                self.annotation(node);
            }
            HirKind::Parameter | HirKind::ReturnType => self.annotation(node),
            HirKind::TypeParameter => {
                for bound in self.children(node, Role::Bound) {
                    self.tasks.push(Task::BoundContext {
                        node: bound,
                        subject: node.ty(),
                        bound: bound.ty(),
                    });
                }
            }
            HirKind::Decorator { .. } => {
                if self.auto_impl_decorators[node.index()] {
                    self.check_auto_impl_decorator(node);
                    return;
                }
                if self.type_fn_decorators[node.index()] {
                    return;
                }
                self.mir.required_types[node.index()] = false;
                if self.builtin_type_decorators[node.index()] {
                    if let Some(expected) = self.builtin_decorator_arg_types[node.index()] {
                        for arg in self.children(node, Role::Argument) {
                            self.fit(arg, expected, arg.ty());
                        }
                    }
                    return;
                }
                self.mir.diagnostics.push(Diagnostic::error(
                    "unsupported decorator",
                    self.mir.hir[node.index()].location,
                ));
            }
            HirKind::ConstructionCheck { configured } => {
                if !*configured || self.children(node, Role::Argument).len() != 1 {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@check requires exactly one check function",
                        self.mir.hir[node.index()].location,
                    ));
                    self.mir.required_types[node.index()] = false;
                } else if !self
                    .check_declarations
                    .iter()
                    .any(|(_, _, check)| *check == node)
                {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@check is supported on structs, newtypes and payload variants",
                        self.mir.hir[node.index()].location,
                    ));
                    self.mir.required_types[node.index()] = false;
                }
            }
            HirKind::Closure => {
                let result = self.child(node, Role::ReturnType).unwrap();
                let body = self.child(node, Role::Body).unwrap();
                self.fit(body, result.ty(), body.ty());
                let mut args = self
                    .children(node, Role::Parameter)
                    .into_iter()
                    .map(HirId::ty)
                    .collect::<Vec<_>>();
                args.push(result.ty());
                self.assign(node, TypeConstructor::Function, args);
            }
            HirKind::Call => {
                if self.type_uses[node.index()] {
                    let result = self.fresh();
                    self.assign(node, TypeConstructor::Meta, vec![result]);
                    self.mark_type_result(result);
                }
                let callee = self.child(node, Role::Callee).unwrap();
                let args = self
                    .children(node, Role::Argument)
                    .into_iter()
                    .map(HirId::ty)
                    .collect::<Vec<_>>();
                self.tasks.push(Task::Call {
                    node,
                    callee: callee.ty(),
                    arguments: args,
                });
            }
            HirKind::TypeApply => {
                self.tasks.push(Task::TypeApply { node });
            }
            HirKind::InferredTypeArgument => {}
            HirKind::Binary(BinaryOperator::StructUpdate) => {
                let left = self.child(node, Role::Left).unwrap().ty();
                let right = self.child(node, Role::Right).unwrap().ty();
                self.same(node, left);
                self.tasks.push(Task::StructUpdate { node, left, right });
            }
            HirKind::Binary(operator) => {
                let operator = *operator;
                let left = self.child(node, Role::Left).unwrap();
                let right = self.child(node, Role::Right).unwrap();
                if matches!(operator, BinaryOperator::Equal | BinaryOperator::NotEqual) {
                    self.tasks.push(Task::ValueEqual {
                        node,
                        left: left.ty(),
                        right: right.ty(),
                    });
                } else if !matches!(operator, BinaryOperator::And | BinaryOperator::Or) {
                    self.equal(
                        left.ty(),
                        right.ty(),
                        Some(self.mir.hir[node.index()].location),
                    );
                }
                match operator {
                    BinaryOperator::Add
                    | BinaryOperator::Subtract
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
                    | BinaryOperator::Remainder => {
                        self.same(node, left.ty());
                        self.tasks.push(Task::Numeric {
                            node,
                            operand: left.ty(),
                        });
                    }
                    BinaryOperator::LessThan
                    | BinaryOperator::LessThanOrEqual
                    | BinaryOperator::GreaterThan
                    | BinaryOperator::GreaterThanOrEqual => {
                        self.assign(node, TypeConstructor::Bool, vec![]);
                        self.tasks.push(Task::Ordered {
                            node,
                            operand: left.ty(),
                        });
                    }
                    BinaryOperator::Equal | BinaryOperator::NotEqual => {
                        self.assign(node, TypeConstructor::Bool, vec![])
                    }
                    BinaryOperator::And | BinaryOperator::Or => {
                        // Short-circuit operands independently satisfy Bool;
                        // a diverging RHS must not unify the LHS with Never.
                        let boolean = self.structure(TypeConstructor::Bool, vec![]);
                        self.fit(left, boolean, left.ty());
                        self.fit(right, boolean, right.ty());
                        self.assign(node, TypeConstructor::Bool, vec![]);
                    }
                    BinaryOperator::BitAnd | BinaryOperator::BitOr | BinaryOperator::BitXor => {
                        self.assign(left, TypeConstructor::Int, vec![]);
                        self.assign(node, TypeConstructor::Int, vec![]);
                    }
                    _ => self.unsupported(node),
                }
            }
            HirKind::If => {
                let condition = self.child(node, Role::Condition).unwrap();
                self.assign(condition, TypeConstructor::Bool, vec![]);
                let values = [Role::Then, Role::Else]
                    .into_iter()
                    .map(|r| self.child(node, r).unwrap().ty())
                    .collect();
                self.tasks.push(Task::Join { node, values });
            }
            HirKind::TypeAscription => {
                let value = self.child(node, Role::Value).unwrap();
                let target = self.child(node, Role::Target).unwrap();
                self.same(node, value.ty());
                self.assign(target, TypeConstructor::Meta, vec![value.ty()]);
            }
            HirKind::Name(_) | HirKind::NativeTypeSlot(_) => {
                self.mir.required_types[node.index()] = false
            }
            _ => self.unsupported(node),
        }
    }
    fn unsupported(&mut self, node: HirId) {
        self.mir.diagnostics.push(Diagnostic::error(
            format!(
                "new type pass has no evidence rule yet for {:?}",
                self.mir.hir[node.index()].kind
            ),
            self.mir.hir[node.index()].location,
        ));
    }
    fn annotation(&mut self, node: HirId) {
        if let Some(annotation) = self.child(node, Role::Annotation) {
            self.assign(annotation, TypeConstructor::Meta, vec![node.ty()]);
        }
    }
    fn solve_task(&mut self, task: Task) -> Option<Task> {
        let contract = match &task {
            Task::Fit { contract, .. } => *contract,
            _ => None,
        };
        let origin = match &task {
            Task::TypeFacet { node, .. }
            | Task::ValueEqual { node, .. }
            | Task::Ordered { node, .. }
            | Task::Reference { node, .. }
            | Task::TypeApply { node }
            | Task::Propagate { node }
            | Task::TupleSpread { node }
            | Task::RecordSpread { node }
            | Task::StructUpdate { node, .. }
            | Task::FieldProjection { node, .. }
            | Task::Unchecked { node, .. }
            | Task::BoundContext { node, .. }
            | Task::DiagnosticInput { node, .. }
            | Task::Call { node, .. }
            | Task::Join { node, .. }
            | Task::Block { node, .. }
            | Task::Projection { node, .. }
            | Task::ConstructorPattern { node, .. }
            | Task::Fit { node, .. }
            | Task::Tuple { node, .. }
            | Task::Member { node, .. }
            | Task::Not { node, .. }
            | Task::Numeric { node, .. } => Some(*node),
            Task::PropagationBottom { body, .. } => Some(*body),
            Task::ShapeEqual { origin, .. }
            | Task::Instantiate { origin, .. }
            | Task::RefineInstance { origin, .. } => *origin,
        };
        let previous = std::mem::replace(&mut self.constraint_origin, origin);
        let previous_contract = std::mem::replace(&mut self.constraint_contract, contract);
        let result = self.solve_task_inner(task);
        self.constraint_origin = previous;
        self.constraint_contract = previous_contract;
        result
    }
    fn solve_task_inner(&mut self, task: Task) -> Option<Task> {
        let task = match self.solve_constraint(task) {
            Ok(done) => return done,
            Err(task) => task,
        };
        let (node, dependencies) = match &task {
            Task::Tuple { node, items } => (*node, items.clone()),
            Task::Member { node, receiver, .. } => (*node, vec![*receiver]),
            Task::Numeric { node, operand }
            | Task::Not { node, operand }
            | Task::Ordered { node, operand } => (*node, vec![*operand]),
            _ => unreachable!(),
        };
        for dependency in dependencies {
            if let TypeState::Conflicted(id) = self.mir.ty_slots[self.root(dependency).index()] {
                let root = self.root(node.ty());
                self.mir.ty_slots[root.index()] = TypeState::Conflicted(id);
                self.revision += 1;
                return None;
            }
        }
        match task {
            Task::Tuple { node, items } => {
                let mut raw = vec![];
                let mut metadata = 0;
                for &item in &items {
                    let Some(term) = self.term(item) else {
                        return Some(Task::Tuple { node, items });
                    };
                    if term.constructor == TypeConstructor::Meta {
                        metadata += 1;
                        raw.push(term.arguments[0]);
                    }
                }
                let expected_meta = self
                    .term(node.ty())
                    .is_some_and(|term| term.constructor == TypeConstructor::Meta);
                if metadata == items.len() && (metadata > 0 || expected_meta) {
                    let tuple = self.structure(TypeConstructor::Tuple, raw);
                    self.assign(node, TypeConstructor::Meta, vec![tuple]);
                } else if metadata == 0 {
                    self.assign(node, TypeConstructor::TupleLiteral, items);
                } else {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        "tuple mixes types and values".into(),
                    );
                }
            }
            Task::Member {
                node,
                receiver,
                name,
            } => return self.member(node, receiver, name),
            Task::Not { node, operand } => {
                let Some(term) = self.term(operand) else {
                    return Some(Task::Not { node, operand });
                };
                if !matches!(
                    term.constructor,
                    TypeConstructor::Bool | TypeConstructor::Int | TypeConstructor::Never
                ) {
                    let message = format!(
                        "! requires Int or Bool, found {}",
                        self.diagnostic_type(operand)
                    );
                    self.conflict(
                        node.ty(),
                        operand,
                        Some(self.mir.hir[node.index()].location),
                        message,
                    );
                }
            }
            Task::Ordered { node, operand } => {
                let Some(term) = self.term(operand) else {
                    return Some(Task::Ordered { node, operand });
                };
                if !matches!(
                    term.constructor,
                    TypeConstructor::Int
                        | TypeConstructor::Float
                        | TypeConstructor::String
                        | TypeConstructor::Never
                ) {
                    let message = format!(
                        "ordered comparison requires Int, Float, or String, found {}",
                        self.diagnostic_type(operand)
                    );
                    self.conflict(
                        node.ty(),
                        operand,
                        Some(self.mir.hir[node.index()].location),
                        message,
                    );
                }
            }
            Task::Numeric { node, operand } => {
                let Some(term) = self.term(operand) else {
                    return Some(Task::Numeric { node, operand });
                };
                if !matches!(
                    term.constructor,
                    TypeConstructor::Int | TypeConstructor::Float | TypeConstructor::Never
                ) {
                    self.conflict(
                        node.ty(),
                        operand,
                        Some(self.mir.hir[node.index()].location),
                        format!(
                            "numeric operand requires Int or Float, found {}",
                            self.diagnostic_type(operand)
                        ),
                    );
                }
            }
            _ => unreachable!(),
        }
        None
    }
}
