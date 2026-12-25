use super::{AutoImplId, AutoInherentId, HirId, HirKind, Mir, Role, SymbolId};
use crate::source::Location;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AutoImplSite {
    Type,
    Field,
    Variant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoImplParamMode {
    Inherit,
    All(Vec<SymbolId>),
    None,
}

#[derive(Clone, Debug)]
pub struct AutoImplTraitSpec {
    pub trait_symbol: SymbolId,
    pub plugin_entry: String,
    pub param_mode: AutoImplParamMode,
    pub spec_node: HirId,
    pub marker_nodes: Vec<HirId>,
    pub location: Location,
}

#[derive(Clone, Debug)]
pub struct AutoImplAttrSpec {
    pub attr_symbol: Option<SymbolId>,
    pub attr_name: String,
    pub trait_symbol: SymbolId,
    pub site: AutoImplSite,
    /// Parameter indices whose contract is `std::meta::ExprArg(Inner)`.
    pub expr_arg_positions: Vec<usize>,
    pub marker_nodes: Vec<HirId>,
    pub location: Location,
}

#[derive(Clone, Debug)]
pub struct AutoImplAttrUse {
    pub attr_symbol: Option<SymbolId>,
    pub attr_name: String,
    pub site: AutoImplSite,
    /// Field or variant name when `site` is `Field` or `Variant`.
    pub member_name: Option<String>,
    pub decorator_node: HirId,
    pub args: Vec<HirId>,
    pub location: Location,
}

#[derive(Clone, Debug)]
pub struct AutoImplRecord {
    pub id: AutoImplId,
    pub target_symbol: SymbolId,
    pub trait_symbol: SymbolId,
    pub plugin_entry: String,
    pub param_mode: AutoImplParamMode,
    pub attr_uses: Vec<AutoImplAttrUse>,
    pub location: Location,
}

#[derive(Clone, Debug)]
pub struct AutoInherentTraitSpec {
    pub trait_symbol: SymbolId,
    pub plugin_entry: String,
    pub param_mode: AutoImplParamMode,
    pub spec_node: HirId,
    pub marker_nodes: Vec<HirId>,
    pub location: Location,
}

#[derive(Clone, Debug)]
pub struct AutoInherentRecord {
    pub id: AutoInherentId,
    pub target_symbol: SymbolId,
    pub trait_symbol: SymbolId,
    pub plugin_entry: String,
    pub param_mode: AutoImplParamMode,
    pub attr_uses: Vec<AutoImplAttrUse>,
    pub location: Location,
}

impl Mir {
    /// Nodes inside `quote!(...)` templates (excluding Stage 0 `$(...)` splice
    /// argument subtrees) stay as quoted Stage 1 AST syntax.
    pub fn quote_template_nodes(&self) -> Vec<bool> {
        let mut quoted = vec![false; self.hir.len()];
        let mut stack: Vec<(HirId, bool)> = self
            .hir
            .iter()
            .enumerate()
            .filter_map(|(_i, n)| {
                if matches!(n.kind, HirKind::Quote) {
                    n.children
                        .iter()
                        .find(|e| e.role == Role::Template)
                        .map(|e| (e.node, true))
                } else {
                    None
                }
            })
            .collect();
        while let Some((node, in_quote)) = stack.pop() {
            if !in_quote {
                continue;
            }
            let kind = &self.hir[node.index()].kind;
            match kind {
                HirKind::Splice | HirKind::SpliceSpread => {
                    quoted[node.index()] = true;
                    continue;
                }
                HirKind::SplicePath(_) => {
                    quoted[node.index()] = true;
                    continue;
                }
                HirKind::SpliceField => {
                    quoted[node.index()] = true;
                    for edge in &self.hir[node.index()].children {
                        if edge.role == Role::Receiver {
                            stack.push((edge.node, true));
                        }
                    }
                    continue;
                }
                _ => {
                    quoted[node.index()] = true;
                    for edge in &self.hir[node.index()].children {
                        stack.push((edge.node, true));
                    }
                }
            }
        }
        quoted
    }

    /// Stage 0 runtime expression roots embedded via `$()` inside one `quote!` node.
    pub fn quote_runtime_splices(&self, quote_node: HirId) -> Vec<HirId> {
        let mut splices = Vec::new();
        let Some(template) = self.hir[quote_node.index()]
            .children
            .iter()
            .find(|e| e.role == Role::Template)
            .map(|e| e.node)
        else {
            return splices;
        };
        let mut stack = vec![template];
        while let Some(node) = stack.pop() {
            match &self.hir[node.index()].kind {
                HirKind::Splice | HirKind::SpliceSpread => {
                    if let Some(val) = self.hir[node.index()]
                        .children
                        .iter()
                        .find(|e| e.role == Role::Value)
                        .map(|e| e.node)
                    {
                        splices.push(val);
                    }
                }
                HirKind::SpliceField => {
                    for edge in &self.hir[node.index()].children {
                        if edge.role == Role::Value {
                            splices.push(edge.node);
                        } else if edge.role == Role::Receiver {
                            stack.push(edge.node);
                        }
                    }
                }
                HirKind::SplicePath(_) => {
                    if let Some(recv) = self.hir[node.index()]
                        .children
                        .iter()
                        .find(|e| e.role == Role::Receiver)
                        .map(|e| e.node)
                    {
                        splices.push(recv);
                    }
                }
                HirKind::Quote => {}
                _ => {
                    for edge in &self.hir[node.index()].children {
                        stack.push(edge.node);
                    }
                }
            }
        }
        splices
    }
}
