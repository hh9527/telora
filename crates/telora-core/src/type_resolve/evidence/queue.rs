//! Append-only evidence graph shared by source obligations and instances.
use super::*;
use std::collections::VecDeque;

impl Solver<'_> {
    pub(in crate::type_resolve) fn request_evidence(
        &mut self,
        subject: TypeId,
        bound: TypeId,
    ) -> usize {
        *self
            .evidence_indices
            .entry((subject, bound))
            .or_insert_with(|| {
                let id = self.mir.evidence.len();
                self.mir.evidence.push(EvidenceNode {
                    subject,
                    bound,
                    state: BoundState::Pending,
                    implementation: None,
                    arguments: vec![],
                    dependencies: vec![],
                    instance: None,
                    auto_impl: None,
                });
                id
            })
    }

    pub(in crate::type_resolve) fn solve_pending_evidence(
        &mut self,
        canonical: &mut Canonical,
        origin: Option<Location>,
    ) -> bool {
        let start = self.evidence_cursor;
        let mut by_trait_and_arg0: BTreeMap<(SymbolId, TypeConstructor), Vec<usize>> =
            BTreeMap::new();
        let mut wildcard_by_trait: BTreeMap<SymbolId, Vec<usize>> = BTreeMap::new();
        let mut unindexed_impls: Vec<usize> = Vec::new();
        for (impl_idx, implementation) in self.mir.trait_implementations.iter().enumerate() {
            match self.impl_head_key(implementation.trait_type) {
                Some((trait_sym, Some(arg0_ctor))) => by_trait_and_arg0
                    .entry((trait_sym, arg0_ctor))
                    .or_default()
                    .push(impl_idx),
                Some((trait_sym, None)) => wildcard_by_trait
                    .entry(trait_sym)
                    .or_default()
                    .push(impl_idx),
                None => unindexed_impls.push(impl_idx),
            }
        }
        while self.evidence_cursor < self.mir.evidence.len() {
            if !self.check_type_expansion(origin) {
                for node in &mut self.mir.evidence[start..] {
                    if node.state == BoundState::Pending {
                        node.state = BoundState::Unresolved;
                    }
                }
                return false;
            }
            let index = self.evidence_cursor;
            self.evidence_cursor += 1;
            let (subject, bound) = (
                self.mir.evidence[index].subject,
                self.mir.evidence[index].bound,
            );
            if let Some(state) = self.direct_evidence(subject, bound) {
                self.mir.evidence[index].state = state;
                continue;
            }
            let Some(raw) = self.meta_type(bound) else {
                self.mir.evidence[index].state = BoundState::Rejected;
                continue;
            };
            let mut candidates: Vec<(usize, BTreeMap<SymbolId, TypeId>)> = vec![];
            let raw_head = self.impl_head_key(raw);
            let candidate_indices: Vec<usize> = match raw_head {
                Some((trait_sym, Some(arg0_ctor))) => by_trait_and_arg0
                    .get(&(trait_sym, arg0_ctor))
                    .into_iter()
                    .flatten()
                    .chain(wildcard_by_trait.get(&trait_sym).into_iter().flatten())
                    .chain(unindexed_impls.iter())
                    .copied()
                    .collect(),
                Some((trait_sym, None)) => wildcard_by_trait
                    .get(&trait_sym)
                    .into_iter()
                    .flatten()
                    .chain(unindexed_impls.iter())
                    .copied()
                    .collect(),
                None => (0..self.mir.trait_implementations.len()).collect(),
            };
            for impl_idx in candidate_indices {
                let implementation = &self.mir.trait_implementations[impl_idx];
                let mut substitutions = BTreeMap::new();
                if self.match_type(implementation.trait_type, raw, &mut substitutions) {
                    let mut applicable = true;
                    if let Some(bridge) = self.compiler_codec_bridge(implementation) {
                        applicable = matches!(
                            self.mir.types[subject.index()].constructor,
                            TypeConstructor::Nominal(sym)
                                if self.mir.codec_attrs.get(&sym).is_some_and(|attrs| match bridge {
                                    CodecBridge::Display => attrs.encode_by_display,
                                    CodecBridge::FromStr => attrs.decode_by_parse,
                                })
                        );
                    } else if self.compiler_regex_parse_bridge(implementation) {
                        applicable = self.mir.regex_parsers.iter().any(|parser| {
                            let mut sub = BTreeMap::new();
                            self.match_type(parser.owner, subject, &mut sub)
                        });
                    }
                    if applicable {
                        candidates.push((impl_idx, substitutions));
                    }
                }
            }
            if candidates.iter().any(|(impl_idx, _)| {
                self.concrete_implementation(&self.mir.trait_implementations[*impl_idx])
            }) {
                candidates.retain(|(impl_idx, _)| {
                    self.concrete_implementation(&self.mir.trait_implementations[*impl_idx])
                });
            } else if let Some(rank) = candidates
                .iter()
                .map(|(impl_idx, _)| {
                    self.fallback_rank(&self.mir.trait_implementations[*impl_idx])
                })
                .max()
            {
                candidates.retain(|(impl_idx, _)| {
                    self.fallback_rank(&self.mir.trait_implementations[*impl_idx]) == rank
                });
            }
            if candidates.len() != 1 {
                self.mir.evidence[index].state = if candidates.is_empty() {
                    BoundState::Rejected
                } else {
                    BoundState::Ambiguous
                };
                continue;
            }
            let (impl_idx, substitutions) = candidates.pop().unwrap();
            let (impl_symbol, impl_auto_impl, impl_requirements) = {
                let implementation = &self.mir.trait_implementations[impl_idx];
                (
                    implementation.symbol,
                    implementation.auto_impl,
                    implementation.requirements.clone(),
                )
            };
            self.mir.evidence[index].auto_impl = impl_auto_impl;
            self.mir.evidence[index].implementation = Some(impl_symbol);
            self.mir.evidence[index].arguments =
                substitutions.iter().map(|(&p, &t)| (p, t)).collect();
            for (parameter, bound) in impl_requirements {
                let Some(&subject) = substitutions.get(&parameter) else {
                    self.mir.evidence[index].state = BoundState::Unresolved;
                    continue;
                };
                let bound = self.substitute_resolved(bound, &substitutions, canonical);
                let dependency = self.request_evidence(subject, bound);
                self.mir.evidence[index].dependencies.push(dependency);
            }
        }
        // A closed old node cannot acquire new dependencies. Propagate only
        // through this appended batch; cycles cannot establish their own proof.
        let count = self.mir.evidence.len() - start;
        let mut waiting = vec![0usize; count];
        let mut dependents = vec![vec![]; count];
        let mut ready = VecDeque::new();
        for index in start..self.mir.evidence.len() {
            let node = &self.mir.evidence[index];
            if node.state != BoundState::Pending {
                continue;
            }
            for &dependency in &node.dependencies {
                if !self.mir.evidence[dependency].state.is_proven() {
                    waiting[index - start] += 1;
                    if dependency >= start {
                        dependents[dependency - start].push(index);
                    }
                }
            }
            if waiting[index - start] == 0 {
                ready.push_back(index);
            }
        }
        while let Some(index) = ready.pop_front() {
            let Some(implementation) = self.mir.evidence[index].implementation else {
                continue;
            };
            self.mir.evidence[index].state = BoundState::Implementation(implementation);
            for &dependent in &dependents[index - start] {
                waiting[dependent - start] -= 1;
                if waiting[dependent - start] == 0 {
                    ready.push_back(dependent);
                }
            }
        }
        for node in &mut self.mir.evidence[start..] {
            if node.state == BoundState::Pending {
                node.state = BoundState::Rejected;
            }
        }
        self.check_type_expansion(origin)
    }
}
