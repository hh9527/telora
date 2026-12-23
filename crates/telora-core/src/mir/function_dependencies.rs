//! Behavioral dependencies extracted from resolved, closed function bodies.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FunctionDependencyFallback {
    /// The body invokes a function-valued parameter. Concrete targets are
    /// propagated over the closed executable in a later analysis step.
    Parameter { symbol: SymbolId, signature: TypeId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FunctionBodyDependency {
    Function(FuncId),
    TopLevel(SymbolId),
    RegexParser(usize),
    Conservative(FunctionDependencyFallback),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedFunction {
    pub id: FuncId,
    pub prototype: FuncProtoId,
    pub root: ExecutionRoot,
    pub dependencies: Vec<FunctionBodyDependency>,
}

/// Deterministic behavioral graph. Data edges remain owned by value layouts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FunctionBodyDependencyGraph {
    functions: Vec<SealedFunction>,
}

struct FunctionIndex {
    ids: BTreeMap<ExecutionRoot, FuncId>,
    by_owner: BTreeMap<SymbolId, Vec<(ExecutionRoot, FuncId)>>,
    signatures: Vec<Option<TypeId>>,
    by_signature: BTreeMap<TypeId, Vec<FuncId>>,
}

impl FunctionIndex {
    fn new(mir: &Mir, roots: &[ExecutionRoot]) -> Self {
        let owners = function_owners(mir, roots);
        let mut index = Self {
            ids: BTreeMap::new(),
            by_owner: BTreeMap::new(),
            signatures: Vec::with_capacity(roots.len()),
            by_signature: BTreeMap::new(),
        };
        for (position, &root) in roots.iter().enumerate() {
            let id = FuncId(position as u32);
            index.ids.insert(root, id);
            if let Some(&owner) = owners.get(&root) {
                index.by_owner.entry(owner).or_default().push((root, id));
            }
            let signature = effective_type(mir, root.instance, root.node);
            index.signatures.push(signature);
            if let Some(signature) = signature {
                index.by_signature.entry(signature).or_default().push(id);
            }
        }
        index
    }
}

struct CallWorkQueue {
    by_caller: Vec<Vec<usize>>,
    pending: BTreeSet<usize>,
}

impl CallWorkQueue {
    fn new(functions: usize, callers: impl Iterator<Item = FuncId>) -> Self {
        let mut queue = Self {
            by_caller: vec![Vec::new(); functions],
            pending: BTreeSet::new(),
        };
        for (index, caller) in callers.enumerate() {
            queue.by_caller[caller.index()].push(index);
            queue.pending.insert(index);
        }
        queue
    }

    fn changed(&mut self, function: FuncId) {
        self.pending
            .extend(self.by_caller[function.index()].iter().copied());
    }
}

impl FunctionBodyDependencyGraph {
    pub fn functions(&self) -> &[SealedFunction] {
        &self.functions
    }

    pub fn function(&self, id: FuncId) -> Option<&SealedFunction> {
        self.functions.get(id.index())
    }

    /// Canonical, stable representation for tests and backend diagnostics.
    pub fn dump(&self) -> String {
        use std::fmt::Write;

        let mut output = String::new();
        for function in &self.functions {
            let _ = writeln!(
                output,
                "func {} proto {} root {} instance {}",
                function.id.index(),
                function.prototype.index(),
                function.root.node.index(),
                function
                    .root
                    .instance
                    .map_or_else(|| "-".to_owned(), |id| id.index().to_string())
            );
            for dependency in &function.dependencies {
                match dependency {
                    FunctionBodyDependency::Function(id) => {
                        let _ = writeln!(output, "  function {}", id.index());
                    }
                    FunctionBodyDependency::TopLevel(symbol) => {
                        let _ = writeln!(output, "  top-level {}", symbol.index());
                    }
                    FunctionBodyDependency::RegexParser(parser) => {
                        let _ = writeln!(output, "  regex-parser {}", parser);
                    }
                    FunctionBodyDependency::Conservative(
                        FunctionDependencyFallback::Parameter { symbol, signature },
                    ) => {
                        let _ = writeln!(
                            output,
                            "  conservative parameter {} signature {}",
                            symbol.index(),
                            signature.index()
                        );
                    }
                }
            }
        }
        output
    }

    /// Sorted transitive behavioral closure, including `root` itself.
    pub fn reachable_functions(&self, root: FuncId) -> Vec<FuncId> {
        let mut pending = vec![root];
        let mut seen = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(function) = self.function(id) else {
                continue;
            };
            pending.extend(function.dependencies.iter().filter_map(
                |dependency| match dependency {
                    FunctionBodyDependency::Function(target) => Some(*target),
                    _ => None,
                },
            ));
        }
        seen.into_iter().collect()
    }

    /// Sorted demand/property dependencies reachable through function bodies.
    pub fn reachable_state(
        &self,
        root: FuncId,
    ) -> (
        Vec<SymbolId>,
        Vec<usize>,
        Vec<FunctionDependencyFallback>,
    ) {
        let mut globals = BTreeSet::new();
        let mut parsers = BTreeSet::new();
        let mut conservative = BTreeSet::new();
        for id in self.reachable_functions(root) {
            let Some(function) = self.function(id) else {
                continue;
            };
            for dependency in &function.dependencies {
                match dependency {
                    FunctionBodyDependency::TopLevel(symbol) => {
                        globals.insert(*symbol);
                    }
                    FunctionBodyDependency::RegexParser(parser) => {
                        parsers.insert(*parser);
                    }
                    FunctionBodyDependency::Conservative(fallback) => {
                        conservative.insert(*fallback);
                    }
                    FunctionBodyDependency::Function(_) => {}
                }
            }
        }
        (
            globals.into_iter().collect(),
            parsers.into_iter().collect(),
            conservative.into_iter().collect(),
        )
    }

    pub(crate) fn build(
        mir: &Mir,
        closure: &ExecutionClosure,
        globals: &BTreeSet<SymbolId>,
        regex_parsers: &[usize],
    ) -> Self {
        let roots = closure
            .nodes()
            .iter()
            .copied()
            .filter(|root| is_function_body(mir, root.node))
            .collect::<Vec<_>>();
        let function_index = FunctionIndex::new(mir, &roots);
        let prototypes = roots
            .iter()
            .map(|root| root.node)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .enumerate()
            .map(|(index, node)| (node, FuncProtoId(index as u32)))
            .collect::<BTreeMap<_, _>>();
        let admitted_parsers = regex_parsers.iter().copied().collect::<BTreeSet<_>>();
        let mut requirement_evidence = BTreeMap::<HirId, Vec<usize>>::new();
        for requirement in &mir.bound_requirements {
            let Some(root) = requirement.evidence else {
                continue;
            };
            requirement_evidence
                .entry(requirement.reference)
                .or_default()
                .push(root);
        }
        let mut call_callees = vec![false; mir.hir.len()];
        for node in &mir.hir {
            if matches!(node.kind, HirKind::Call) {
                for edge in &node.children {
                    if edge.role == Role::Callee {
                        call_callees[edge.node.index()] = true;
                    }
                }
            }
        }
        let parameter_targets = propagate_parameter_targets(mir, &roots, &function_index);
        let mut functions = Vec::with_capacity(roots.len());
        let mut seen_stamp = vec![0u32; mir.hir.len()];
        let mut stamp = 0u32;
        for (index, root) in roots.iter().copied().enumerate() {
            let mut dependencies = BTreeSet::new();
            let mut pending = body_roots(mir, root.node);
            stamp = stamp.wrapping_add(1);
            if stamp == 0 {
                seen_stamp.fill(0);
                stamp = 1;
            }
            while let Some(node) = pending.pop() {
                if seen_stamp[node.index()] == stamp {
                    continue;
                }
                seen_stamp[node.index()] = stamp;
                if node != root.node && is_function_body(mir, node) {
                    if let Some(&target) = function_index.ids.get(&ExecutionRoot {
                        node,
                        instance: root.instance,
                    }) {
                        dependencies.insert(FunctionBodyDependency::Function(target));
                    }
                    continue;
                }
                let mut evidence = requirement_evidence.get(&node).cloned().unwrap_or_default();
                if let Some(instance) = root.instance {
                    evidence.extend(
                        mir.generic_instances[instance.index()]
                            .evidence(node)
                            .iter()
                            .copied(),
                    );
                }
                dependencies.extend(
                    evidence_regex_parsers(mir, &evidence, &admitted_parsers)
                        .into_iter()
                        .map(FunctionBodyDependency::RegexParser),
                );
                if let Some(record) = mir.staged_calls.get(&node)
                    && let StagedRuntimeTarget::Local(runtime_symbol) = record.runtime_target
                {
                    dependencies.insert(FunctionBodyDependency::TopLevel(runtime_symbol));
                }
                if let Some(symbol) = resolved_symbol(mir, node) {
                    if globals.contains(&symbol) {
                        dependencies.insert(FunctionBodyDependency::TopLevel(symbol));
                    }
                    if matches!(mir.symbols[symbol.index()].kind, SymbolKind::Parameter)
                        && call_callees[node.index()]
                        && let Some(signature) = effective_type(mir, root.instance, node)
                        && mir.types[signature.index()].constructor == TypeConstructor::Function
                    {
                        let targets = parameter_targets
                            .get(&(FuncId(index as u32), symbol))
                            .filter(|targets| !targets.is_empty());
                        if let Some(targets) = targets {
                            dependencies.extend(
                                targets
                                    .iter()
                                    .copied()
                                    .map(FunctionBodyDependency::Function),
                            );
                        } else {
                            dependencies.insert(FunctionBodyDependency::Conservative(
                                FunctionDependencyFallback::Parameter { symbol, signature },
                            ));
                        }
                    }
                    let selected = selected_instance(mir, root.instance, node);
                    for &(target_root, target) in
                        function_index.by_owner.get(&symbol).into_iter().flatten()
                    {
                        if selected.is_none() || target_root.instance == selected {
                            dependencies.insert(FunctionBodyDependency::Function(target));
                        }
                    }
                }
                pending.extend(runtime_children(mir, node));
            }
            let fallback_signatures = dependencies
                .iter()
                .filter_map(|dependency| match dependency {
                    FunctionBodyDependency::Conservative(
                        FunctionDependencyFallback::Parameter { signature, .. },
                    ) => Some(*signature),
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            for signature in fallback_signatures {
                dependencies.extend(
                    function_index
                        .by_signature
                        .get(&signature)
                        .into_iter()
                        .flatten()
                        .copied()
                        .map(FunctionBodyDependency::Function),
                );
            }
            functions.push(SealedFunction {
                id: FuncId(index as u32),
                prototype: prototypes[&root.node],
                root,
                dependencies: dependencies.into_iter().collect(),
            });
        }
        Self { functions }
    }
}

fn evidence_regex_parsers(
    mir: &Mir,
    roots: &[usize],
    admitted: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let mut pending = roots.to_vec();
    let mut seen = BTreeSet::new();
    let mut parsers = BTreeSet::new();
    while let Some(index) = pending.pop() {
        if !seen.insert(index) {
            continue;
        }
        let evidence = &mir.evidence[index];
        pending.extend(evidence.dependencies.iter().copied());
        let is_regex_bridge = evidence.implementation.is_some_and(|symbol| {
            mir.symbols[symbol.index()].module.is_some_and(|module| {
                mir.modules[module.index()]
                    .native
                    .as_ref()
                    .is_some_and(|native| native.id == 19)
            })
        });
        if is_regex_bridge {
            for (parser_index, binding) in mir.regex_parsers.iter().enumerate() {
                if admitted.contains(&parser_index) && binding.owner == evidence.subject {
                    parsers.insert(parser_index);
                }
            }
        }
    }
    parsers
}

#[derive(Clone, Debug)]
struct CallSite {
    caller: FuncId,
    context: Option<GenericInstanceId>,
    callee: HirId,
    arguments: Vec<HirId>,
}

#[cfg(test)]
mod work_queue_tests {
    use super::*;

    #[test]
    fn parameter_growth_reschedules_only_consumers_and_deduplicates() {
        let callers =
            std::iter::repeat_n(FuncId(0), 10_000).chain([FuncId(1), FuncId(2), FuncId(1)]);
        let mut queue = CallWorkQueue::new(3, callers);
        let mut processed = 0;
        while queue.pending.pop_first().is_some() {
            processed += 1;
        }
        assert_eq!(processed, 10_003);
        for _ in 0..100 {
            queue.changed(FuncId(1));
        }
        assert_eq!(
            queue.pending.iter().copied().collect::<Vec<_>>(),
            [10_000, 10_002]
        );
        while queue.pending.pop_first().is_some() {
            processed += 1;
        }
        assert_eq!(processed, 10_005);
        queue.changed(FuncId(2));
        assert_eq!(queue.pending.pop_first(), Some(10_001));
        assert!(queue.pending.is_empty());
    }
}

fn propagate_parameter_targets(
    mir: &Mir,
    roots: &[ExecutionRoot],
    functions: &FunctionIndex,
) -> BTreeMap<(FuncId, SymbolId), BTreeSet<FuncId>> {
    let call_sites = roots
        .iter()
        .enumerate()
        .flat_map(|(index, root)| {
            function_body_nodes(mir, root.node)
                .into_iter()
                .filter(|&node| matches!(mir.hir[node.index()].kind, HirKind::Call))
                .filter_map(move |node| {
                    let syntax = &mir.hir[node.index()];
                    let callee = syntax
                        .children
                        .iter()
                        .find(|edge| edge.role == Role::Callee)?
                        .node;
                    Some(CallSite {
                        caller: FuncId(index as u32),
                        context: root.instance,
                        callee,
                        arguments: syntax
                            .children
                            .iter()
                            .filter(|edge| edge.role == Role::Argument)
                            .map(|edge| edge.node)
                            .collect(),
                    })
                })
        })
        .collect::<Vec<_>>();
    let mut targets = BTreeMap::<(FuncId, SymbolId), BTreeSet<FuncId>>::new();
    let mut queue = CallWorkQueue::new(roots.len(), call_sites.iter().map(|call| call.caller));
    while let Some(index) = queue.pending.pop_first() {
        let call = &call_sites[index];
        let callees = possible_functions(
            mir,
            call.caller,
            call.context,
            call.callee,
            functions,
            &targets,
        );
        if callees.is_empty() {
            continue;
        }
        let arguments = call
            .arguments
            .iter()
            .map(|&argument| {
                possible_functions(
                    mir,
                    call.caller,
                    call.context,
                    argument,
                    functions,
                    &targets,
                )
            })
            .collect::<Vec<_>>();
        for callee in callees {
            let Some(function) = roots.get(callee.index()) else {
                continue;
            };
            let parameters = mir.hir[function.node.index()]
                .children
                .iter()
                .filter(|edge| edge.role == Role::Parameter)
                .filter_map(|edge| mir.hir_symbols[edge.node.index()]);
            for (parameter, values) in parameters.zip(&arguments) {
                let entry = targets.entry((callee, parameter)).or_default();
                let previous = entry.len();
                entry.extend(values.iter().copied());
                if entry.len() != previous {
                    // Only calls in this function read its parameter targets.
                    queue.changed(callee);
                }
            }
        }
    }
    targets
}

fn function_body_nodes(mir: &Mir, root: HirId) -> Vec<HirId> {
    let mut pending = body_roots(mir, root);
    let mut seen = BTreeSet::new();
    while let Some(node) = pending.pop() {
        if !seen.insert(node) {
            continue;
        }
        if node != root && is_function_body(mir, node) {
            continue;
        }
        pending.extend(runtime_children(mir, node));
    }
    seen.into_iter().collect()
}

fn possible_functions(
    mir: &Mir,
    caller: FuncId,
    context: Option<GenericInstanceId>,
    source: HirId,
    functions: &FunctionIndex,
    parameter_targets: &BTreeMap<(FuncId, SymbolId), BTreeSet<FuncId>>,
) -> BTreeSet<FuncId> {
    let signature = effective_type(mir, context, source);
    let mut result = BTreeSet::new();
    let mut pending = vec![source];
    let mut seen = BTreeSet::new();
    while let Some(node) = pending.pop() {
        if !seen.insert(node) {
            continue;
        }
        if is_function_body(mir, node) {
            if let Some(&target) = functions.ids.get(&ExecutionRoot {
                node,
                instance: context,
            }) {
                result.insert(target);
            }
            continue;
        }
        if let Some(symbol) = resolved_symbol(mir, node) {
            if matches!(mir.symbols[symbol.index()].kind, SymbolKind::Parameter) {
                result.extend(
                    parameter_targets
                        .get(&(caller, symbol))
                        .into_iter()
                        .flatten()
                        .copied(),
                );
                continue;
            }
            let selected = selected_instance(mir, context, node);
            let mut found = false;
            for &(target_root, target) in functions.by_owner.get(&symbol).into_iter().flatten() {
                if selected.is_none() || target_root.instance == selected {
                    result.insert(target);
                    found = true;
                }
            }
            if found {
                continue;
            }
            pending.extend(mir.symbols[symbol.index()].declarations.iter().copied());
        }
        pending.extend(runtime_children(mir, node));
    }
    result.retain(|id| {
        signature.is_none_or(|signature| functions.signatures[id.index()] == Some(signature))
    });
    result
}

fn is_function_body(mir: &Mir, node: HirId) -> bool {
    matches!(mir.hir[node.index()].kind, HirKind::Closure)
}

fn body_roots(mir: &Mir, node: HirId) -> Vec<HirId> {
    let body = mir.hir[node.index()]
        .children
        .iter()
        .find(|edge| edge.role == Role::Body)
        .map(|edge| edge.node);
    body.into_iter().collect()
}

fn runtime_children(mir: &Mir, node: HirId) -> Box<dyn Iterator<Item = HirId> + '_> {
    if matches!(mir.hir[node.index()].kind, HirKind::Quote) {
        return Box::new(mir.quote_runtime_splices(node).into_iter());
    }
    if let Some(record) = mir.staged_calls.get(&node) {
        let mut arg_index = 0usize;
        let mut runtime_args = Vec::new();
        for edge in &mir.hir[node.index()].children {
            if edge.role == Role::Argument {
                let is_type = record.arg_is_type.get(arg_index).copied().unwrap_or(false);
                arg_index += 1;
                if !is_type {
                    runtime_args.push(edge.node);
                }
            }
        }
        return Box::new(runtime_args.into_iter());
    }
    Box::new(mir.hir[node.index()].children.iter().filter_map(move |edge| {
        (!matches!(
            edge.role,
            Role::Annotation
                | Role::TypeParameter
                | Role::Bound
                | Role::ReturnType
                | Role::Decorator
                | Role::Name
                | Role::Target
                | Role::Attribute
                | Role::Template
        ) && !(matches!(mir.hir[node.index()].kind, HirKind::TypeApply)
            && edge.role != Role::Callee))
            .then_some(edge.node)
    }))
}

fn resolved_symbol(mir: &Mir, node: HirId) -> Option<SymbolId> {
    let slot = mir.hir[node.index()].resolution?;
    match mir.resolve_slots[slot.index()] {
        ResolveState::Bound(symbol) => Some(symbol),
        _ => None,
    }
}

fn selected_instance(
    mir: &Mir,
    context: Option<GenericInstanceId>,
    node: HirId,
) -> Option<GenericInstanceId> {
    context
        .and_then(|id| mir.generic_instances[id.index()].reference(node))
        .or_else(|| mir.generic_references[node.index()].and_then(GenericReference::instance))
        .or_else(|| {
            context
                .and_then(|id| mir.generic_instances[id.index()].implementation(node))
                .or(mir.implementation_instances[node.index()])
        })
}

fn effective_type(mir: &Mir, context: Option<GenericInstanceId>, node: HirId) -> Option<TypeId> {
    if let Some(instance) = context {
        mir.generic_instances[instance.index()].ty(node)
    } else {
        match mir.ty_slots[node.index()] {
            TypeState::Known(ty) => Some(ty),
            _ => None,
        }
    }
}

fn function_owners(mir: &Mir, roots: &[ExecutionRoot]) -> BTreeMap<ExecutionRoot, SymbolId> {
    let declarations = mir
        .symbols
        .iter()
        .enumerate()
        .flat_map(|(index, symbol)| {
            symbol
                .declarations
                .iter()
                .copied()
                .map(move |node| (node, SymbolId(index as u32)))
        })
        .collect::<BTreeMap<_, _>>();
    let mut parents = BTreeMap::<HirId, Vec<HirId>>::new();
    for (index, node) in mir.hir.iter().enumerate() {
        let parent = HirId(index as u32);
        for edge in &node.children {
            parents.entry(edge.node).or_default().push(parent);
        }
    }
    for values in parents.values_mut() {
        values.sort_unstable();
        values.dedup();
    }
    let mut result = BTreeMap::new();
    for &root in roots {
        let mut pending = vec![(root.node, 0usize)];
        let mut seen = BTreeSet::new();
        let mut nearest = None;
        let mut candidates = Vec::new();
        while let Some((node, distance)) = pending.pop() {
            if !seen.insert(node) || nearest.is_some_and(|nearest| distance > nearest) {
                continue;
            }
            if let Some(&symbol) = declarations.get(&node) {
                nearest = Some(distance);
                candidates.push(symbol);
                continue;
            }
            pending.extend(
                parents
                    .get(&node)
                    .into_iter()
                    .flatten()
                    .map(|&parent| (parent, distance + 1)),
            );
        }
        if let Some(symbol) = candidates.into_iter().min() {
            result.insert(root, symbol);
        }
    }
    result
}
