//! Static admission of executable HIR and already selected instances.
use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExecutionRoot {
    pub node: HirId,
    pub instance: Option<GenericInstanceId>,
}

/// Deterministic dependency closure; all admitted nodes have concrete value types.
pub struct ExecutionClosure {
    nodes: Vec<ExecutionRoot>,
}

impl ExecutionClosure {
    pub fn nodes(&self) -> &[ExecutionRoot] {
        &self.nodes
    }
}

/// Publication capability for one entry and its closed initialization graph.
/// This owns the type image and borrows immutable MIR; backends only consume IDs.
pub struct SealedExecutable<'a> {
    sealed: SealedMir<'a>,
    root: HirId,
    globals: Vec<SymbolId>,
    instances: BTreeSet<GenericInstanceId>,
    regex_parsers: Vec<usize>,
    checks: Vec<usize>,
    auto_impls: Vec<AutoImplId>,
    closure: ExecutionClosure,
    function_dependencies: FunctionBodyDependencyGraph,
}

impl<'a> SealedExecutable<'a> {
    pub fn sealed_mir(&self) -> &SealedMir<'a> {
        &self.sealed
    }
    pub fn root(&self) -> HirId {
        self.root
    }
    pub fn globals(&self) -> &[SymbolId] {
        &self.globals
    }
    pub fn instances(&self) -> &BTreeSet<GenericInstanceId> {
        &self.instances
    }
    pub fn regex_parsers(&self) -> &[usize] {
        &self.regex_parsers
    }
    pub fn checks(&self) -> &[usize] {
        &self.checks
    }
    pub fn auto_impls(&self) -> &[AutoImplId] {
        &self.auto_impls
    }
    pub fn closure(&self) -> &ExecutionClosure {
        &self.closure
    }
    pub fn function_dependencies(&self) -> &FunctionBodyDependencyGraph {
        &self.function_dependencies
    }
}

impl Mir {
    pub fn seal_export(&self, export: SymbolId) -> Result<SealedExecutable<'_>, Vec<Diagnostic>> {
        self.seal()?.seal_export(export)
    }
}

impl<'a> SealedMir<'a> {
    /// Final publication after entry selection; no later pass may add instances.
    pub fn seal_export(self, export: SymbolId) -> Result<SealedExecutable<'a>, Vec<Diagnostic>> {
        let mir = self.mir();
        let failure = |message: &str| {
            vec![Diagnostic {
                severity: crate::source::Severity::Error,
                message: message.into(),
                locs: vec![],
            }]
        };
        let symbol = mir
            .symbols
            .get(export.index())
            .ok_or_else(|| failure("execution export has no symbol"))?;
        let ResolveState::Bound(target) = symbol.resolution else {
            return Err(failure("execution export is not resolved"));
        };
        self.seal_target_symbol(target)
    }

    /// Seal a specific value declaration symbol (including private module-level `static` bindings).
    pub fn seal_symbol(self, sym: SymbolId) -> Result<SealedExecutable<'a>, Vec<Diagnostic>> {
        let mir = self.mir();
        let failure = |message: &str| {
            vec![Diagnostic {
                severity: crate::source::Severity::Error,
                message: message.into(),
                locs: vec![],
            }]
        };
        let symbol = mir
            .symbols
            .get(sym.index())
            .ok_or_else(|| failure("execution symbol does not exist"))?;
        let target = match symbol.resolution {
            ResolveState::Bound(t) => t,
            _ => sym,
        };
        self.seal_target_symbol(target)
    }

    fn seal_target_symbol(self, target: SymbolId) -> Result<SealedExecutable<'a>, Vec<Diagnostic>> {
        let mir = self.mir();
        let failure = |message: &str| {
            vec![Diagnostic {
                severity: crate::source::Severity::Error,
                message: message.into(),
                locs: vec![],
            }]
        };
        if !matches!(
            mir.symbols[target.index()].kind,
            SymbolKind::Declaration(
                BindingKind::Let
                    | BindingKind::Def
                    | BindingKind::Native
                    | BindingKind::Decl
                    | BindingKind::Impl
            )
        ) {
            return Err(failure("execution export must name a value declaration"));
        }
        let node = *mir.symbols[target.index()]
            .declarations
            .last()
            .ok_or_else(|| failure("execution export has no declaration"))?;
        let mut roots = vec![ExecutionRoot {
            node,
            instance: None,
        }];
        let regex_parsers: Vec<usize> = mir
            .regex_parsers
            .iter()
            .enumerate()
            .filter(|(_, parser)| parser.concrete)
            .map(|(index, parser)| {
                roots.push(ExecutionRoot {
                    node: parser.regex_expr,
                    instance: parser.instance,
                });
                index
            })
            .collect();
        parse_adapter_roots(mir, &regex_parsers, &mut roots);
        let checks = mir
            .construction_checks
            .iter()
            .enumerate()
            .filter(|(_, check)| check.concrete)
            .map(|(index, check)| {
                roots.push(ExecutionRoot {
                    node: check.checker,
                    instance: check.instance,
                });
                index
            })
            .collect();
        self.publish_execution(node, roots, regex_parsers, checks)
    }

    pub fn seal_sdk_roots(self, symbols: &[SymbolId]) -> Result<SealedExecutable<'a>, Vec<Diagnostic>> {
        let mir = self.mir();
        let failure = |message: &str| {
            vec![Diagnostic {
                severity: crate::source::Severity::Error,
                message: message.into(),
                locs: vec![],
            }]
        };
        if symbols.is_empty() {
            return Err(failure(
                "SDK build requires at least one exported @meta::staged_fn, @meta::abi_export, in-SDK @meta::type_fn, or @meta::auto_inherent/@meta::auto_impl trait",
            ));
        }
        let mut roots = Vec::with_capacity(symbols.len());
        let mut first_node = None;
        for &sym in symbols {
            let Some(symbol) = mir.symbols.get(sym.index()) else {
                return Err(failure("SDK runtime export has no symbol"));
            };
            if !matches!(
                symbol.kind,
                SymbolKind::Declaration(
                    BindingKind::Let
                        | BindingKind::Def
                        | BindingKind::Native
                        | BindingKind::Decl
                        | BindingKind::Impl
                )
            ) {
                return Err(failure("SDK runtime export must name a value declaration"));
            }
            let node = *symbol
                .declarations
                .last()
                .ok_or_else(|| failure("SDK runtime export has no declaration"))?;
            if first_node.is_none() {
                first_node = Some(node);
            }
            roots.push(ExecutionRoot {
                node,
                instance: None,
            });
        }
        let first_node = first_node.ok_or_else(|| failure("SDK build has no runtime roots"))?;
        let regex_parsers: Vec<usize> = mir
            .regex_parsers
            .iter()
            .enumerate()
            .filter(|(_, parser)| parser.concrete)
            .map(|(index, parser)| {
                roots.push(ExecutionRoot {
                    node: parser.regex_expr,
                    instance: parser.instance,
                });
                index
            })
            .collect();
        parse_adapter_roots(mir, &regex_parsers, &mut roots);
        let checks = mir
            .construction_checks
            .iter()
            .enumerate()
            .filter(|(_, check)| check.concrete)
            .map(|(index, check)| {
                roots.push(ExecutionRoot {
                    node: check.checker,
                    instance: check.instance,
                });
                index
            })
            .collect();
        self.publish_execution(first_node, roots, regex_parsers, checks)
    }

    pub fn has_module_roots(&self, modules: &[ModuleId]) -> bool {
        let mir = self.mir();
        let modules = modules.iter().copied().collect::<BTreeSet<_>>();
        for (index, symbol) in mir.symbols.iter().enumerate() {
            if matches!(
                symbol.kind,
                SymbolKind::Declaration(
                    BindingKind::Let | BindingKind::Def | BindingKind::Decl | BindingKind::Native
                )
            ) && !symbol
                .declarations
                .iter()
                .any(|node| mir.value_materializations[node.index()].is_some())
                && symbol.module.is_some_and(|module| {
                    modules.contains(&module) && mir.is_global_symbol(SymbolId(index as u32))
                })
                && (mir.symbol_generics[index].is_empty()
                    || mir
                        .generic_instances()
                        .any(|(_, instance)| instance.concrete && instance.symbol == SymbolId(index as u32)))
            {
                return true;
            }
        }
        mir.regex_parsers.iter().any(|parser| {
            parser.concrete && modules.contains(&mir.hir[parser.decorator.index()].module)
        }) || mir.construction_checks.iter().any(|check| {
            check.concrete && modules.contains(&mir.hir[check.checker.index()].module)
        })
    }

    /// Module checking initializes every concrete declaration in its module set.
    pub fn seal_modules(
        self,
        modules: &[ModuleId],
    ) -> Result<SealedExecutable<'a>, Vec<Diagnostic>> {
        let mir = self.mir();
        let modules = modules.iter().copied().collect::<BTreeSet<_>>();
        let mut globals = BTreeSet::new();
        for (index, symbol) in mir.symbols.iter().enumerate() {
            if matches!(
                symbol.kind,
                SymbolKind::Declaration(
                    BindingKind::Let | BindingKind::Def | BindingKind::Decl | BindingKind::Native
                )
            ) && !symbol
                .declarations
                .iter()
                .any(|node| mir.value_materializations[node.index()].is_some())
                && symbol.module.is_some_and(|module| {
                    modules.contains(&module) && mir.is_global_symbol(SymbolId(index as u32))
                })
            {
                globals.insert(SymbolId(index as u32));
            }
        }
        let mut roots = vec![];
        for &symbol in &globals {
            if mir.symbol_generics[symbol.index()].is_empty() {
                roots.extend(
                    mir.symbols[symbol.index()]
                        .declarations
                        .iter()
                        .map(|&node| ExecutionRoot {
                            node,
                            instance: None,
                        }),
                );
            }
        }
        for (id, instance) in mir.generic_instances() {
            if instance.concrete && globals.contains(&instance.symbol) {
                roots.extend(
                    mir.symbols[instance.symbol.index()]
                        .declarations
                        .iter()
                        .map(|&node| ExecutionRoot {
                            node,
                            instance: Some(id),
                        }),
                );
            }
        }
        let regex_parsers: Vec<usize> = mir
            .regex_parsers
            .iter()
            .enumerate()
            .filter(|(_, parser)| {
                parser.concrete && modules.contains(&mir.hir[parser.decorator.index()].module)
            })
            .map(|(index, parser)| {
                roots.push(ExecutionRoot {
                    node: parser.regex_expr,
                    instance: parser.instance,
                });
                index
            })
            .collect();
        parse_adapter_roots(mir, &regex_parsers, &mut roots);
        let checks = mir
            .construction_checks
            .iter()
            .enumerate()
            .filter(|(_, check)| {
                check.concrete && modules.contains(&mir.hir[check.checker.index()].module)
            })
            .map(|(index, check)| {
                roots.push(ExecutionRoot {
                    node: check.checker,
                    instance: check.instance,
                });
                index
            })
            .collect();
        let Some(node) = roots.first().map(|root| root.node) else {
            return Err(vec![Diagnostic {
                severity: crate::source::Severity::Error,
                message: "module execution plan has no concrete root".into(),
                locs: vec![],
            }]);
        };
        self.publish_execution(node, roots, regex_parsers, checks)
    }

    /// Collect AutoImpls reachable from `export` without building the full
    /// `FunctionBodyDependencyGraph`.
    pub fn auto_impls_for_export(self, export: SymbolId) -> Result<Vec<AutoImplId>, Vec<Diagnostic>> {
        let mir = self.mir();
        let failure = |message: &str| {
            vec![Diagnostic {
                severity: crate::source::Severity::Error,
                message: message.into(),
                locs: vec![],
            }]
        };
        let symbol = mir
            .symbols
            .get(export.index())
            .ok_or_else(|| failure("execution export has no symbol"))?;
        let ResolveState::Bound(target) = symbol.resolution else {
            return Err(failure("execution export is not resolved"));
        };
        if !matches!(
            mir.symbols[target.index()].kind,
            SymbolKind::Declaration(
                BindingKind::Let
                    | BindingKind::Def
                    | BindingKind::Native
                    | BindingKind::Decl
                    | BindingKind::Impl
            )
        ) {
            return Err(failure("execution export must name a value declaration"));
        }
        let node = *mir.symbols[target.index()]
            .declarations
            .last()
            .ok_or_else(|| failure("execution export has no declaration"))?;
        if mir.auto_impls.is_empty() {
            return Ok(Vec::new());
        }
        let mut roots = vec![ExecutionRoot {
            node,
            instance: None,
        }];
        let regex_parsers: Vec<usize> = mir
            .regex_parsers
            .iter()
            .enumerate()
            .filter(|(_, parser)| parser.concrete)
            .map(|(index, parser)| {
                roots.push(ExecutionRoot {
                    node: parser.regex_expr,
                    instance: parser.instance,
                });
                index
            })
            .collect();
        parse_adapter_roots(mir, &regex_parsers, &mut roots);
        for check in &mir.construction_checks {
            if check.concrete {
                roots.push(ExecutionRoot {
                    node: check.checker,
                    instance: check.instance,
                });
            }
        }
        let (_, _, _, auto_impls) = self.publish_closure(roots)?;
        Ok(auto_impls)
    }

    /// Collect all AutoImpls reachable from `modules` plus any declared on non-std
    /// types in those modules (for module-wide checking and test harnesses).
    pub fn auto_impls_in_modules(
        self,
        modules: &[ModuleId],
    ) -> Result<Vec<AutoImplId>, Vec<Diagnostic>> {
        let mir = self.mir();
        if mir.auto_impls.is_empty() {
            return Ok(Vec::new());
        }
        let module_set: BTreeSet<ModuleId> = modules.iter().copied().collect();
        let mut ids = if self.has_module_roots(modules) {
            let mut globals = BTreeSet::new();
            for (index, symbol) in mir.symbols.iter().enumerate() {
                if matches!(
                    symbol.kind,
                    SymbolKind::Declaration(
                        BindingKind::Let | BindingKind::Def | BindingKind::Decl | BindingKind::Native
                    )
                ) && !symbol
                    .declarations
                    .iter()
                    .any(|node| mir.value_materializations[node.index()].is_some())
                    && symbol.module.is_some_and(|module| {
                        module_set.contains(&module) && mir.is_global_symbol(SymbolId(index as u32))
                    })
                {
                    globals.insert(SymbolId(index as u32));
                }
            }
            let mut roots = vec![];
            for &symbol in &globals {
                if mir.symbol_generics[symbol.index()].is_empty() {
                    roots.extend(
                        mir.symbols[symbol.index()]
                            .declarations
                            .iter()
                            .map(|&node| ExecutionRoot {
                                node,
                                instance: None,
                            }),
                    );
                }
            }
            for (id, instance) in mir.generic_instances() {
                if instance.concrete && globals.contains(&instance.symbol) {
                    roots.extend(
                        mir.symbols[instance.symbol.index()]
                            .declarations
                            .iter()
                            .map(|&node| ExecutionRoot {
                                node,
                                instance: Some(id),
                            }),
                    );
                }
            }
            let regex_parsers: Vec<usize> = mir
                .regex_parsers
                .iter()
                .enumerate()
                .filter(|(_, parser)| {
                    parser.concrete
                        && module_set.contains(&mir.hir[parser.decorator.index()].module)
                })
                .map(|(index, parser)| {
                    roots.push(ExecutionRoot {
                        node: parser.regex_expr,
                        instance: parser.instance,
                    });
                    index
                })
                .collect();
            parse_adapter_roots(mir, &regex_parsers, &mut roots);
            for check in &mir.construction_checks {
                if check.concrete
                    && module_set.contains(&mir.hir[check.checker.index()].module)
                {
                    roots.push(ExecutionRoot {
                        node: check.checker,
                        instance: check.instance,
                    });
                }
            }
            if roots.is_empty() {
                Vec::new()
            } else {
                let (_, _, _, auto_impls) = self.publish_closure(roots)?;
                auto_impls
            }
        } else {
            Vec::new()
        };
        let mut seen: BTreeSet<AutoImplId> = ids.iter().copied().collect();
        for (idx, record) in mir.auto_impls.iter().enumerate() {
            if let Some(m) = mir.symbols[record.target_symbol.index()].module
                && module_set.contains(&m)
                && !mir.modules[m.index()].name.starts_with("std")
            {
                let id = AutoImplId(idx as u32);
                if seen.insert(id) {
                    ids.push(id);
                }
            }
        }
        Ok(ids)
    }

    fn publish_closure(
        &self,
        roots: Vec<ExecutionRoot>,
    ) -> Result<
        (
            ExecutionClosure,
            BTreeSet<SymbolId>,
            BTreeSet<GenericInstanceId>,
            Vec<AutoImplId>,
        ),
        Vec<Diagnostic>,
    > {
        let mir = self.mir();
        let mut roots = roots.into_iter().collect::<BTreeSet<_>>();
        let closure = loop {
            let current = roots.iter().copied().collect::<Vec<_>>();
            let closure = self.execution_closure(&current)?;
            let mut added = false;
            for evidence in &mir.evidence {
                let Some(symbol) = evidence.implementation else {
                    continue;
                };
                let selected = mir.symbols[symbol.index()]
                    .declarations
                    .iter()
                    .any(|&node| {
                        closure
                            .nodes()
                            .binary_search(&ExecutionRoot {
                                node,
                                instance: evidence.instance,
                            })
                            .is_ok()
                    });
                if !selected {
                    continue;
                }
                let mut pending = evidence.dependencies.clone();
                let mut seen = BTreeSet::new();
                while let Some(index) = pending.pop() {
                    if !seen.insert(index) {
                        continue;
                    }
                    let dependency = &mir.evidence[index];
                    pending.extend(dependency.dependencies.iter().copied());
                    let Some(symbol) = dependency.implementation else {
                        continue;
                    };
                    for &node in &mir.symbols[symbol.index()].declarations {
                        added |= roots.insert(ExecutionRoot {
                            node,
                            instance: dependency.instance,
                        });
                    }
                }
            }
            if !added {
                break closure;
            }
        };
        let mut globals = BTreeSet::new();
        let mut instances = BTreeSet::new();
        for root in closure.nodes() {
            if let Some(instance) = root.instance
                && matches!(
                    mir.symbols[mir.generic_instances[instance.index()].symbol.index()].kind,
                    SymbolKind::Declaration(
                        BindingKind::Let
                            | BindingKind::Def
                            | BindingKind::Native
                            | BindingKind::Decl
                            | BindingKind::Impl
                    )
                )
            {
                instances.insert(instance);
            }
            let Some(symbol) = mir.hir_symbols[root.node.index()] else {
                continue;
            };
            if matches!(
                mir.hir[root.node.index()].kind,
                HirKind::Binding {
                    kind: BindingKind::Let
                        | BindingKind::Def
                        | BindingKind::Native
                        | BindingKind::Decl
                        | BindingKind::Impl,
                    ..
                }
            ) && mir.is_global_symbol(symbol) {
                globals.insert(symbol);
            }
        }
        let auto_impls = collect_reachable_auto_impls(mir, &closure, &instances);
        Ok((closure, globals, instances, auto_impls))
    }

    fn publish_execution(
        self,
        node: HirId,
        roots: Vec<ExecutionRoot>,
        regex_parsers: Vec<usize>,
        checks: Vec<usize>,
    ) -> Result<SealedExecutable<'a>, Vec<Diagnostic>> {
        let mir = self.mir();
        let (closure, globals, instances, auto_impls) = self.publish_closure(roots)?;
        let function_dependencies =
            FunctionBodyDependencyGraph::build(mir, &closure, &globals, &regex_parsers);
        Ok(SealedExecutable {
            sealed: self,
            root: node,
            globals: globals.into_iter().collect(),
            instances,
            regex_parsers,
            checks,
            auto_impls,
            closure,
            function_dependencies,
        })
    }
}

fn collect_reachable_auto_impls(
    mir: &Mir,
    closure: &ExecutionClosure,
    instances: &BTreeSet<GenericInstanceId>,
) -> Vec<AutoImplId> {
    if mir.auto_impls.is_empty() {
        return Vec::new();
    }
    let mut pending = Vec::new();
    for requirement in &mir.bound_requirements {
        if let Some(evidence) = requirement.evidence
            && closure
                .nodes()
                .binary_search(&ExecutionRoot {
                    node: requirement.reference,
                    instance: None,
                })
                .is_ok()
        {
            pending.push(evidence);
        }
    }
    for instance_id in instances {
        for (_, evs) in &mir.generic_instances[instance_id.index()].evidence {
            pending.extend(evs.iter().copied());
        }
    }
    // Also follow references whose generic instance wasn't collected into `instances`
    // (e.g. generic function invocations referenced inside closures).
    for root in closure.nodes() {
        let instance = root.instance.or_else(|| {
            mir.generic_references[root.node.index()].and_then(GenericReference::instance)
        });
        if let Some(instance_id) = instance {
            for (_, evs) in &mir.generic_instances[instance_id.index()].evidence {
                pending.extend(evs.iter().copied());
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut auto_impls = BTreeSet::new();
    while let Some(index) = pending.pop() {
        if !seen.insert(index) {
            continue;
        }
        let node = &mir.evidence[index];
        if let Some(id) = node.auto_impl {
            auto_impls.insert(id);
        }
        pending.extend(node.dependencies.iter().copied());
    }
    auto_impls.into_iter().collect()
}

fn parse_adapter_roots(mir: &Mir, regex_parsers: &[usize], roots: &mut Vec<ExecutionRoot>) {
    let regex_parsers = regex_parsers.iter().copied().collect::<BTreeSet<_>>();
    let mut pending = mir
        .parse_adapters
        .iter()
        .filter(|adapter| regex_parsers.contains(&adapter.parser))
        .filter_map(|adapter| mir.bound_requirements[adapter.requirement].evidence)
        .collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    while let Some(index) = pending.pop() {
        if !seen.insert(index) {
            continue;
        }
        let evidence = &mir.evidence[index];
        pending.extend(evidence.dependencies.iter().copied());
        let Some(symbol) = evidence.implementation else {
            continue;
        };
        roots.extend(
            mir.symbols[symbol.index()]
                .declarations
                .iter()
                .map(|&node| ExecutionRoot {
                    node,
                    instance: evidence.instance,
                }),
        );
    }
}

impl SealedMir<'_> {
    /// Check executable roots without evaluating code or selecting new instances.
    /// Callers include their initialization/property roots as well as the entry.
    pub fn validate_execution_roots(&self, roots: &[ExecutionRoot]) -> Result<(), Vec<Diagnostic>> {
        self.execution_closure(roots).map(|_| ())
    }

    pub fn execution_closure(
        &self,
        roots: &[ExecutionRoot],
    ) -> Result<ExecutionClosure, Vec<Diagnostic>> {
        let mir = self.mir();
        let mut pending = roots.to_vec();
        let mut seen = BTreeSet::new();
        let mut closed_types = BTreeSet::new();
        let mut diagnostics = vec![];
        while let Some(root) = pending.pop() {
            if !seen.insert(root) {
                continue;
            }
            let Some(node) = mir.hir.get(root.node.index()) else {
                diagnostics.push(Diagnostic {
                    severity: crate::source::Severity::Error,
                    message: "execution root has no HIR node".into(),
                    locs: vec![],
                });
                continue;
            };
            let instance = match root.instance {
                Some(id) => match mir
                    .generic_instances
                    .get(id.index())
                    .filter(|instance| instance.concrete)
                {
                    Some(instance) => Some(instance),
                    None => {
                        diagnostics.push(Diagnostic::error(
                            "execution requires a concrete generic instance",
                            node.location,
                        ));
                        continue;
                    }
                },
                None => None,
            };
            if mir.required_types[root.node.index()] {
                let ty = if let Some(instance) = instance {
                    instance.ty(root.node)
                } else {
                    match mir.ty_slots[root.node.index()] {
                        TypeState::Known(ty) => Some(ty),
                        _ => None,
                    }
                };
                let closed = ty.is_some_and(|ty| {
                    if closed_types.contains(&ty) {
                        return true;
                    }
                    let mut types = vec![ty];
                    let mut visited = BTreeSet::new();
                    while let Some(ty) = types.pop() {
                        if closed_types.contains(&ty) || !visited.insert(ty) {
                            continue;
                        }
                        let Some(shape) = mir.types.get(ty.index()) else {
                            return false;
                        };
                        if matches!(
                            shape.constructor,
                            TypeConstructor::Parameter(_)
                                | TypeConstructor::Bound(_)
                                | TypeConstructor::Quantified(_)
                        ) {
                            return false;
                        }
                        types.extend(shape.arguments.iter().copied());
                        if let Some(layout) =
                            mir.type_layouts.get(ty.index()).and_then(Option::as_ref)
                        {
                            types.push(layout.body);
                            types.extend(layout.members.iter().flatten().copied());
                        }
                    }
                    closed_types.extend(visited);
                    true
                });
                if !closed {
                    diagnostics.push(Diagnostic::error(
                        "executable value requires a fully determined type",
                        node.location,
                    ));
                    continue;
                }
            }
            // A materialization consumes a type-domain identity, not a runtime
            // export or initializer. Its closed type was validated above.
            if mir.value_materializations[root.node.index()].is_some() {
                continue;
            }
            let reference = if let Some(instance) = instance {
                instance.reference(root.node)
            } else {
                mir.generic_references[root.node.index()].and_then(GenericReference::instance)
            }
            .or_else(|| {
                if let Some(instance) = instance {
                    instance.implementation(root.node)
                } else {
                    mir.implementation_instances[root.node.index()]
                }
            });
            if let Some(id) = reference {
                if let Some(selected) = mir.generic_instances.get(id.index()) {
                    for &node in &mir.symbols[selected.symbol.index()].declarations {
                        pending.push(ExecutionRoot {
                            node,
                            instance: Some(id),
                        });
                    }
                } else {
                    diagnostics.push(Diagnostic::error(
                        "execution reference has no generic instance",
                        node.location,
                    ));
                }
            } else if let Some(slot) = node.resolution
                && let ResolveState::Bound(symbol) = mir.resolve_slots[slot.index()]
            {
                if mir.is_global_symbol(symbol) && matches!(
                    mir.symbols[symbol.index()].kind,
                    SymbolKind::Declaration(
                        BindingKind::Let
                            | BindingKind::Def
                            | BindingKind::Native
                            | BindingKind::Decl
                            | BindingKind::Impl
                    )
                ) {
                    pending.extend(
                        mir.symbols[symbol.index()]
                            .declarations
                            .iter()
                            .map(|&node| ExecutionRoot {
                                node,
                                instance: None,
                            }),
                    );
                }
            }
            match mir.member_selections[root.node.index()] {
                Some(
                    MemberSelection::TraitMember {
                        implementation: Some(symbol),
                        ..
                    }
                    | MemberSelection::TraitMethod {
                        implementation: Some(symbol),
                        ..
                    },
                ) if reference.is_none() => {
                    pending.extend(
                        mir.symbols[symbol.index()]
                            .declarations
                            .iter()
                            .map(|&node| ExecutionRoot {
                                node,
                                instance: None,
                            }),
                    );
                }
                Some(
                    MemberSelection::InherentMethod { symbol }
                    | MemberSelection::InherentAssoc { symbol },
                ) => {
                    if let Some(instance) = reference {
                        pending.extend(
                            mir.symbols[symbol.index()]
                                .declarations
                                .iter()
                                .map(|&node| ExecutionRoot {
                                    node,
                                    instance: Some(instance),
                                }),
                        );
                    } else if mir.symbol_generics[symbol.index()].is_empty() {
                        pending.extend(
                            mir.symbols[symbol.index()]
                                .declarations
                                .iter()
                                .map(|&node| ExecutionRoot {
                                    node,
                                    instance: None,
                                }),
                        );
                    }
                }
                _ => {}
            }
            // These nodes contain static syntax, not child value computations.
            if matches!(
                node.kind,
                HirKind::TypeMetadata
                    | HirKind::TypeOperation(_)
                    | HirKind::TypeSyntax
                    | HirKind::Binding {
                        kind: BindingKind::Native | BindingKind::Decl,
                        ..
                    }
            ) || (matches!(
                node.kind,
                HirKind::Binding {
                    kind: BindingKind::Def,
                    ..
                }
            ) && mir.hir_symbols[root.node.index()].is_some_and(|sym| {
                mir.abi_imports.contains_key(&sym) || mir.static_values.contains_key(&sym)
            }))
            {
                continue;
            }
            if matches!(
                mir.member_selections[root.node.index()],
                Some(MemberSelection::TraitMethod { .. } | MemberSelection::InherentMethod { .. })
            ) {
                for edge in &node.children {
                    if edge.role == Role::Receiver {
                        pending.push(ExecutionRoot {
                            node: edge.node,
                            instance: root.instance,
                        });
                    }
                }
                continue;
            }
            if matches!(
                mir.member_selections[root.node.index()],
                Some(
                    MemberSelection::NewtypeConstructor
                        | MemberSelection::EnumVariant { .. }
                        | MemberSelection::TraitMember { .. }
                        | MemberSelection::InherentAssoc { .. }
                        | MemberSelection::Boolean(_)
                )
            ) {
                continue;
            }
            if matches!(mir.hir[root.node.index()].kind, HirKind::Quote) {
                for splice in mir.quote_runtime_splices(root.node) {
                    pending.push(ExecutionRoot {
                        node: splice,
                        instance: root.instance,
                    });
                }
                continue;
            }
            if let Some(record) = mir.staged_calls.get(&root.node) {
                if let StagedRuntimeTarget::Local(runtime_symbol) = record.runtime_target {
                    for &rt_decl in &mir.symbols[runtime_symbol.index()].declarations {
                        pending.push(ExecutionRoot {
                            node: rt_decl,
                            instance: None,
                        });
                    }
                }
                let mut arg_index = 0usize;
                for edge in &node.children {
                    if edge.role == Role::Argument {
                        let is_type = record.arg_is_type.get(arg_index).copied().unwrap_or(false);
                        arg_index += 1;
                        if !is_type {
                            pending.push(ExecutionRoot {
                                node: edge.node,
                                instance: root.instance,
                            });
                        }
                    }
                }
                continue;
            }
            for edge in &node.children {
                if matches!(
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
                ) || matches!(node.kind, HirKind::TypeApply) && edge.role != Role::Callee
                {
                    continue;
                }
                // A template declaration is visited through its selected instances.
                if edge.role == Role::Binding
                    && mir.hir_symbols[edge.node.index()]
                        .is_some_and(|symbol| !mir.symbol_generics[symbol.index()].is_empty())
                {
                    continue;
                }
                pending.push(ExecutionRoot {
                    node: edge.node,
                    instance: root.instance,
                });
            }
        }
        if diagnostics.is_empty() {
            Ok(ExecutionClosure {
                nodes: seen.into_iter().collect(),
            })
        } else {
            Err(diagnostics)
        }
    }
}
