//! Session-owned, partially solved IR. No resolver, type checker or VM lives here.
use crate::source::{Diagnostic, Location, SourceDatabase, SourceId};
use crate::syntax::kinds::{
    BinaryOperator, BindingKind, BlameAction, DeclaredInitializerKind, UnaryOperator,
};
use crate::syntax::telora::cst::{CstData, NodeRef};
use std::fmt::Write;

mod abi;
mod auto_impl;
mod constraint_outcomes;
mod declaration_contracts;
mod executable;
mod function_dependencies;
mod materializations;
mod record_boundaries;
mod resolution;
mod seal;
mod static_data;
mod substitution;
mod type_fn;
mod type_schemes;
pub use abi::{AbiExportRecord, AbiImportSpec};
pub use auto_impl::{
    AutoImplAttrSpec, AutoImplAttrUse, AutoImplParamMode, AutoImplRecord, AutoImplSite,
    AutoImplTraitSpec, AutoInherentRecord, AutoInherentTraitSpec,
};
pub use declaration_contracts::{DeclarationContract, DeclarationContractState};
pub use executable::{ExecutionClosure, ExecutionRoot, SealedExecutable};
pub use function_dependencies::{
    FunctionBodyDependency, FunctionBodyDependencyGraph, FunctionDependencyFallback, SealedFunction,
};
pub use resolution::{ResolutionFacts, ResolveTask};
pub use seal::SealedMir;
pub use static_data::StaticValue;
pub use substitution::TypeSubstitution;
pub use type_fn::*;

macro_rules! id {
    ($($name:ident),*) => {$(
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub(crate) u32);
        impl $name { pub fn index(self) -> usize { self.0 as usize } }
    )*};
}
id!(
    ModuleId,
    HirId,
    ResolveSlotId,
    SymbolId,
    TypeSlotId,
    TypeId,
    ConflictId
);
id!(ScopeId);
id!(TypeSchemeId, SchemeNodeId);

impl ModuleId {
    pub fn from_index(index: usize) -> Self {
        Self(index.try_into().expect("module index exceeds u32"))
    }
}

/// A normalized quantified type. Scheme identity describes a type contract,
/// not the runtime identity of a function implementing that contract.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct TypeScheme {
    pub parameter_count: u32,
    pub body: SchemeNodeId,
    pub bounds: Vec<(u32, SchemeNodeId)>,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum SchemeNode {
    Known(TypeId),
    Bound(u32),
    Apply {
        constructor: TypeConstructor,
        arguments: Vec<SchemeNodeId>,
    },
}
id!(TypeTermId, TypeConflictId);
id!(GenericInstanceId);
id!(AutoImplId);
id!(AutoInherentId);
id!(FuncId, FuncProtoId);

/// The type pass decides whether a reference publishes a quantified contract
/// or selects a declaration instance. Consumers must not infer this from names
/// or from missing instance IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenericReference {
    /// A static export of a declaration contract; never an executable value.
    Scheme {
        symbol: SymbolId,
        scheme: TypeSchemeId,
    },
    /// The type pass has selected this use's instance before publication.
    Instance(GenericInstanceId),
}

impl GenericReference {
    pub fn instance(self) -> Option<GenericInstanceId> {
        match self {
            Self::Instance(instance) => Some(instance),
            Self::Scheme { .. } => None,
        }
    }
}

/// A statically instantiated declaration. The source HIR is shared; this
/// instance supplies its normalized types and reference edges without cloning
/// syntax or requiring downstream consumers to apply substitutions.
#[derive(Debug)]
pub struct GenericInstance {
    pub symbol: SymbolId,
    pub concrete: bool,
    pub arguments: Vec<(SymbolId, TypeId)>,
    pub signature: TypeId,
    pub types: Vec<(HirId, TypeId)>,
    pub references: Vec<(HirId, GenericInstanceId)>,
    pub implementations: Vec<(HirId, GenericInstanceId)>,
    pub evidence: Vec<(HirId, Vec<usize>)>,
    pub adjustments: Vec<(HirId, TypeId)>,
}

impl Mir {
    pub fn is_inherent_member_symbol(&self, symbol: SymbolId) -> bool {
        self.inherent_member_symbols.contains(&symbol)
    }

    pub fn is_global_symbol(&self, symbol: SymbolId) -> bool {
        let def = &self.symbols[symbol.index()];
        def.module.is_some_and(|module| {
            def.scope.is_some()
                && (def.scope == self.module_scopes[module.index()]
                    || self.is_inherent_member_symbol(symbol))
        })
    }

    /// Stable instance identities paired with their solved records.
    pub fn generic_instances(&self) -> impl Iterator<Item = (GenericInstanceId, &GenericInstance)> {
        self.generic_instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (GenericInstanceId(index as u32), instance))
    }
}

impl GenericInstance {
    pub fn implementation(&self, node: HirId) -> Option<GenericInstanceId> {
        self.implementations
            .binary_search_by_key(&node, |(node, _)| *node)
            .ok()
            .map(|index| self.implementations[index].1)
    }
    pub fn adjustment(&self, node: HirId) -> Option<TypeId> {
        self.adjustments
            .binary_search_by_key(&node, |(node, _)| *node)
            .ok()
            .map(|index| self.adjustments[index].1)
    }
    pub fn ty(&self, node: HirId) -> Option<TypeId> {
        self.types
            .binary_search_by_key(&node, |(node, _)| *node)
            .ok()
            .map(|index| self.types[index].1)
    }

    pub fn reference(&self, node: HirId) -> Option<GenericInstanceId> {
        self.references
            .binary_search_by_key(&node, |(node, _)| *node)
            .ok()
            .map(|index| self.references[index].1)
    }

    pub fn evidence(&self, node: HirId) -> &[usize] {
        self.evidence
            .binary_search_by_key(&node, |(node, _)| *node)
            .ok()
            .map_or(&[], |index| self.evidence[index].1.as_slice())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleTarget {
    Bound(ModuleId),
    Unresolved(String),
    Conflicted(Vec<ModuleId>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleKind {
    Source,
    Data,
}

#[derive(Debug)]
pub enum ModuleState {
    Unloaded,
    Source {
        source: SourceId,
        syntax_valid: bool,
        cst: CstData,
        body: HirId,
    },
    Data {
        body: HirId,
    },
    Unavailable(String),
}

#[derive(Debug)]
pub struct Module {
    pub native: Option<NativeModule>,
    pub name: String,
    pub kind: ModuleKind,
    pub state: ModuleState,
    pub imports: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct NativeTypeId {
    pub module: u32,
    pub slot: u32,
}
impl NativeTypeId {
    pub const TEST: Self = Self {
        module: 33,
        slot: 0,
    };
    /// Native ABI identity used by diagnostic syntax and the source inventory.
    pub const BLAME_ERROR: Self = Self {
        module: 34,
        slot: 0,
    };
}
#[derive(Clone, Debug)]
pub enum NativeTypeRule {
    Primitive(TypeConstructor),
    Constructor(TypeFunction),
    Opaque,
}
#[derive(Clone, Debug)]
pub struct NativeModule {
    pub id: u32,
    pub types: Vec<(u32, NativeTypeRule)>,
}

#[derive(Clone, Debug)]
pub struct Import {
    pub owner: ModuleId,
    /// None for a configured implicit dependency, such as the prelude.
    pub syntax: Option<HirId>,
    pub request: String,
    pub target: ModuleTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveState {
    Pending,
    Bound(SymbolId),
    Unresolved,
    Conflicted(ConflictId),
    /// A type-directed member constraint, not an unperformed name lookup.
    Member {
        receiver: HirId,
        name: HirId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolKind {
    Declaration(BindingKind),
    Parameter,
    TypeParameter,
    Pattern,
    Import,
    Export,
    Namespace(ModuleId),
}
#[derive(Clone, Debug)]
pub struct Symbol {
    pub native_type: Option<NativeTypeId>,
    pub module: Option<ModuleId>,
    pub name: String,
    pub kind: SymbolKind,
    pub declarations: Vec<HirId>,
    pub scope: Option<ScopeId>,
    pub resolution: ResolveState,
}
#[derive(Clone, Copy, Debug)]
pub struct ScopeBinding {
    pub symbol: SymbolId,
    pub after: Option<HirId>,
}
#[derive(Clone, Debug)]
pub struct Scope {
    pub parent: Option<ScopeId>,
    pub module: ModuleId,
    pub bindings: Vec<ScopeBinding>,
    pub open_imports: Vec<usize>,
}
#[derive(Clone, Debug)]
pub enum ResolveConflict {
    DuplicateDefinition {
        name: String,
        definitions: Vec<SymbolId>,
    },
    AmbiguousImport {
        name: String,
        candidates: Vec<SymbolId>,
    },
    ModuleCandidates {
        candidates: Vec<ModuleId>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeState {
    Unknown,
    ProxyTo(TypeSlotId),
    /// A provisional constructor whose arguments may still be unsolved slots.
    Structure(TypeTermId),
    Known(TypeId),
    Conflicted(TypeConflictId),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TypeConstructor {
    Int,
    Float,
    String,
    Bytes,
    Bool,
    Never,
    Type,
    TypeOf,
    Option,
    Result,
    FoldControl,
    Unchecked,
    TypeFunction(TypeFunction),
    StagedTypeFn(TypeFnId),
    StagedFn(StagedFnId),
    TypeIndex(TypeIndexId),
    Nominal(SymbolId),
    Native(NativeTypeId),
    Tuple,
    Array,
    ArrayLiteral,
    TupleLiteral,
    TypeList,
    Dict,
    Function,
    /// A closed function-value contract: body followed by (binder, bound)
    /// type pairs. Bounds are obligations only when the contract is applied.
    Quantified(u32),
    Bound(u32),
    Record(Vec<String>),
    /// Structural bodies exposed by metadata resolve; all child IDs are solved
    /// before sealing. Enum flags identify which members consume an argument.
    Newtype,
    Enum(Vec<(String, bool)>),
    Meta,
    Namespace(ModuleId),
    Parameter(SymbolId),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TypeFunction {
    Array,
    Map,
    Option,
    Result,
    FoldControl,
    TypeOf,
    Unchecked,
    Tuple,
    Func,
}

#[derive(Debug)]
pub struct TypeDefinition {
    pub symbol: SymbolId,
    pub operation: TypeOperation,
    pub parameters: Vec<SymbolId>,
    pub members: Vec<TypeMember>,
}
#[derive(Debug)]
pub struct TypeMember {
    pub name: String,
    pub syntax: HirId,
    pub payload: Option<TypeSlotId>,
}

/// Fully applied nominal member types, indexed by the owner's TypeId. Member
/// order is canonical member-name order; None denotes a nullary enum variant only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeLayout {
    pub members: Vec<Option<TypeId>>,
    pub body: TypeId,
}

#[derive(Clone, Copy, Debug)]
pub enum MemberSelection {
    /// A type declaration used as a value; the node has Fn(payload) -> Owner.
    NewtypeConstructor,
    /// A constructor pattern whose origin is a newtype declaration/type alias.
    NewtypePattern,
    TraitMember {
        index: u32,
        implementation: Option<SymbolId>,
    },
    TraitMethod {
        index: u32,
        implementation: Option<SymbolId>,
    },
    InherentAssoc {
        symbol: SymbolId,
    },
    InherentMethod {
        symbol: SymbolId,
    },
    Boolean(bool),
    RecordField,
    DictField,
    EnumVariant {
        index: u32,
    },
}

/// A type-domain identity materialized at this HIR expression's Loc. Its
/// signature is the node's solved type (or the selected generic instance type).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ValueMaterialization {
    Boolean(bool),
    EnumVariant { index: u32 },
    NewtypeConstructor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PropertySite {
    Type,
    Field(u32),
    Variant(u32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodecAttrs {
    pub rename_all: bool,
    pub untagged: bool,
    pub encode_by_display: bool,
    pub decode_by_parse: bool,
    pub marker_nodes: Vec<HirId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegexParseBinding {
    pub owner: TypeId,
    pub decorator: HirId,
    pub regex_expr: HirId,
    pub concrete: bool,
    pub instance: Option<GenericInstanceId>,
}

#[derive(Debug, Clone)]
pub struct ConstructionCheck {
    pub owner: TypeId,
    pub site: PropertySite,
    pub checker: HirId,
    pub signature: TypeId,
    /// Template contracts remain inspectable, but only concrete checks execute.
    pub concrete: bool,
    /// Closed node types and references for this applied owner's checker body.
    pub instance: Option<GenericInstanceId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundState {
    Pending,
    Assumed(SymbolId),
    Implementation(SymbolId),
    Ambiguous,
    Unresolved,
    Rejected,
}

impl BoundState {
    pub fn is_proven(self) -> bool {
        matches!(self, Self::Assumed(_) | Self::Implementation(_))
    }
}

#[derive(Clone, Debug)]
pub struct InherentMember {
    pub name: String,
    pub symbol: SymbolId,
    pub node: HirId,
    pub is_pub: bool,
    pub is_native: bool,
    pub method_params: Vec<SymbolId>,
    pub is_receiver_method: bool,
}

#[derive(Clone, Debug)]
pub struct InherentImplementation {
    pub symbol: SymbolId,
    pub module: ModuleId,
    pub target_type: TypeId,
    pub impl_params: Vec<SymbolId>,
    pub requirements: Vec<(SymbolId, TypeId)>,
    pub members: Vec<InherentMember>,
}

#[derive(Clone, Debug)]
pub struct TraitImplementation {
    pub symbol: SymbolId,
    /// A trait skeleton applied to its target, possibly with rigid parameters.
    pub trait_type: TypeId,
    pub requirements: Vec<(SymbolId, TypeId)>,
    /// Compiler-owned derivation is the last-resort implementation. Source
    /// modules cannot declare this flag.
    pub compiler_fallback: bool,
    /// Synthetic zero-execution AutoImpl placeholder awaiting Stage 0 backfill.
    pub auto_impl: Option<AutoImplId>,
}

#[derive(Debug)]
pub struct BoundRequirement {
    pub subject: TypeSlotId,
    /// The instantiated type expression describing the bound.
    pub bound: TypeSlotId,
    pub reference: HirId,
    pub state: BoundState,
    pub evidence: Option<usize>,
}

/// A node in the session's static evidence graph, retained for code generation.
#[derive(Debug)]
pub struct EvidenceNode {
    pub subject: TypeId,
    pub bound: TypeId,
    pub state: BoundState,
    pub implementation: Option<SymbolId>,
    pub arguments: Vec<(SymbolId, TypeId)>,
    pub dependencies: Vec<usize>,
    /// Closed generic implementation selected for code generation.
    pub instance: Option<GenericInstanceId>,
    /// Stage 0 AutoImpl obligation selected for this evidence node.
    pub auto_impl: Option<AutoImplId>,
}

/// A compiler-generated `T: FromStr` obligation required by a sealed builtin
/// adapter rather than by an authored trait-member expression.
#[derive(Debug)]
pub struct ParseAdapter {
    pub target: TypeId,
    pub parser: usize,
    pub requirement: usize,
}
#[derive(Clone, Debug)]
pub struct TypeTerm {
    pub constructor: TypeConstructor,
    pub arguments: Vec<TypeSlotId>,
}
#[derive(Clone, Debug)]
pub struct ResolvedType {
    pub constructor: TypeConstructor,
    pub arguments: Vec<TypeId>,
}
#[derive(Debug)]
pub struct TypeConflict {
    /// Syntax obligation being checked when this relation failed.
    pub origin: Option<HirId>,
    /// Explicit annotations that supplied this use's expected contract.
    pub contracts: Vec<HirId>,
    pub left: TypeSlotId,
    pub right: TypeSlotId,
    pub location: Option<Location>,
    pub message: String,
    pub resolve_origin: Option<ResolveFailure>,
    /// The exact diagnostic emitted for this failed constraint, if any.
    /// Inherited resolve failures reuse their earlier diagnostic instead.
    pub diagnostic: Option<usize>,
}

/// An inherited static result, not a new type-solver diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveFailure {
    Conflict(ConflictId),
    Reference(ResolveSlotId),
    Symbol(SymbolId),
}

/// Syntax-owned type slots use the HIR node's index; additional inference slots
/// may be appended later without changing those identities.
#[derive(Clone, Debug)]
pub struct HirNode {
    pub module: ModuleId,
    /// Logical reference into this module's CST; synthesized nodes can share
    /// a source node. Compiler-only nodes need not have a syntax origin.
    pub origin: Option<HirOrigin>,
    pub location: Location,
    pub kind: HirKind,
    pub children: Vec<Edge>,
    pub resolution: Option<ResolveSlotId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HirOrigin {
    Source(NodeRef),
    Desugared(NodeRef),
}
impl HirId {
    pub fn ty(self) -> TypeSlotId {
        TypeSlotId(self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Binding,
    Result,
    Name,
    TypeParameter,
    Bound,
    Annotation,
    Value,
    Decorator,
    Callee,
    Argument,
    Operand,
    Left,
    Right,
    Receiver,
    Target,
    Namespace,
    Index,
    Parameter,
    ReturnType,
    Body,
    Condition,
    Then,
    Else,
    Pattern,
    Guard,
    Arm,
    Field,
    Item,
    Subject,
    Elaboration,
    Part,
    Attribute,
    Template,
    PublicMember,
    PrivateMember,
}
#[derive(Clone, Copy, Debug)]
pub struct Edge {
    pub role: Role,
    pub node: HirId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeOperation {
    Function,
    Tuple,
    Unit,
    Record,
    Struct,
    Newtype,
    Enum,
}

/// Each operation retains its syntax payload and explicitly labelled child
/// edges. No node owns another HIR node or contains a resolved type descriptor.
#[derive(Clone, Debug)]
pub enum HirKind {
    /// A required semantic position for which syntax supplied no information.
    /// It contributes no evidence and cannot be sealed or evaluated.
    Missing,
    NativeTypeSlot(i64),
    TypeOperation(TypeOperation),
    TypeMember {
        name: String,
        nullary: bool,
    },
    TraitAttribute {
        name: String,
        nullary: bool,
    },
    Quote,
    Splice,
    SpliceSpread,
    SpliceField,
    SplicePath(String),
    Block,
    Binding {
        kind: BindingKind,
        initializer: Option<DeclaredInitializerKind>,
        imported: Option<String>,
    },
    Name(String),
    Parameter,
    TypeParameter,
    OptionalBound,
    ReturnType,
    Decorator {
        configured: bool,
    },
    ConstructionCheck {
        configured: bool,
    },
    Int(i64),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    Atom(String),
    Variable(String),
    StaticPath(Vec<String>),
    InterpolatedString,
    Array,
    Tuple,
    Spread,
    TypeSyntax,
    TypeMetadata,
    Dict,
    DictField,
    Unary(UnaryOperator),
    Propagate,
    Return,
    Panic,
    Raise(BlameAction),
    Debug {
        message: Option<String>,
        expression: String,
    },
    TypeAscription,
    Binary(BinaryOperator),
    Field,
    MethodTarget,
    FieldProjection,
    Index,
    TupleProjection(usize),
    Call,
    TypeApply,
    InferredTypeArgument,
    Closure,
    If,
    IfLet,
    LetElse,
    Match,
    MatchArm {
        irrefutable: bool,
    },
    Wildcard,
    PatternName(String),
    TaggedPattern(String),
    ConstructorPattern,
    TuplePattern,
    StructPattern,
    PatternField,
}

#[derive(Default)]
pub struct Mir {
    pub sources: SourceDatabase,
    pub modules: Vec<Module>,
    pub roots: Vec<ModuleTarget>,
    pub imports: Vec<Import>,
    pub hir: Vec<HirNode>,
    pub resolve_slots: Vec<ResolveState>,
    pub symbols: Vec<Symbol>,
    pub scopes: Vec<Scope>,
    pub hir_scopes: Vec<Option<ScopeId>>,
    pub hir_symbols: Vec<Option<SymbolId>>,
    pub module_scopes: Vec<Option<ScopeId>>,
    pub exports: Vec<Vec<SymbolId>>,
    pub declaration_contracts: Vec<DeclarationContract>,
    /// Completeness established before any value implementation constraints.
    pub declaration_contract_ready: Vec<bool>,
    pub resolve_conflicts: Vec<ResolveConflict>,
    /// Syntax-only query results and pending dependencies of symbol mini passes.
    pub resolution_facts: ResolutionFacts,
    pub symbols_closed: bool,
    pub ty_slots: Vec<TypeState>,
    pub symbol_types: Vec<TypeSlotId>,
    pub symbol_generics: Vec<Vec<SymbolId>>,
    pub symbol_schemes: Vec<Option<TypeSchemeId>>,
    pub type_schemes: Vec<TypeScheme>,
    pub scheme_nodes: Vec<SchemeNode>,
    /// Per-reference generic substitutions produced by the type pass. Argument
    /// slots are normalized with the rest of the graph; consumers must use
    /// their solved outcome rather than matching signatures again. A generic
    /// body may refer to a rigid outer parameter here.
    pub type_instances: Vec<Vec<(SymbolId, TypeSlotId)>>,
    pub generic_instances: Vec<GenericInstance>,
    pub generic_references: Vec<Option<GenericReference>>,
    pub implementation_instances: Vec<Option<GenericInstanceId>>,
    pub type_terms: Vec<TypeTerm>,
    pub types: Vec<ResolvedType>,
    /// Reusable working slots for the current resolved-type substitution.
    pub type_substitution: TypeSubstitution,
    pub type_layouts: Vec<Option<TypeLayout>>,
    pub member_selections: Vec<Option<MemberSelection>>,
    pub value_materializations: Vec<Option<ValueMaterialization>>,
    pub type_definitions: Vec<TypeDefinition>,
    pub codec_attrs: std::collections::BTreeMap<SymbolId, CodecAttrs>,
    pub regex_parsers: Vec<RegexParseBinding>,
    pub construction_checks: Vec<ConstructionCheck>,
    /// Implicit construction boundaries; the source expression retains its own type.
    pub value_adjustments: Vec<Option<TypeSlotId>>,
    /// Expected signatures at authored function-value uses. These retain the
    /// obligation independently of the adjustment chosen by type solving.
    pub callable_boundaries: Vec<Option<TypeSlotId>>,
    /// Lexical function/module boundary for each propagation expression.
    pub propagation_boundaries: Vec<Option<HirId>>,
    pub bound_requirements: Vec<BoundRequirement>,
    pub trait_implementations: Vec<TraitImplementation>,
    pub inherent_implementations: Vec<InherentImplementation>,
    pub inherent_member_symbols: std::collections::BTreeSet<SymbolId>,
    pub trait_member_is_receiver: std::collections::BTreeMap<(SymbolId, String), bool>,
    pub auto_impl_traits: Vec<AutoImplTraitSpec>,
    pub auto_impl_attrs: Vec<AutoImplAttrSpec>,
    pub auto_impls: Vec<AutoImplRecord>,
    pub auto_inherent_traits: Vec<AutoInherentTraitSpec>,
    pub auto_inherents: Vec<AutoInherentRecord>,
    pub type_fns: Vec<TypeFnSpec>,
    pub indexed_types: std::collections::BTreeMap<SymbolId, HirId>,
    pub type_indices: Vec<CanonicalTypeIndex>,
    pub computed_record_types: std::collections::BTreeSet<TypeId>,
    pub type_fn_const_nodes: Vec<bool>,
    pub staged_fns: Vec<StagedFnSpec>,
    pub staged_calls: std::collections::BTreeMap<HirId, StagedCallRecord>,
    pub abi_exports: Vec<AbiExportRecord>,
    pub abi_imports: std::collections::BTreeMap<SymbolId, AbiImportSpec>,
    pub static_binding_nodes: std::collections::BTreeSet<HirId>,
    pub static_bindings: std::collections::BTreeSet<SymbolId>,
    pub static_values: std::collections::BTreeMap<SymbolId, StaticValue>,
    pub evidence: Vec<EvidenceNode>,
    pub parse_adapters: Vec<ParseAdapter>,
    pub type_conflicts: Vec<TypeConflict>,
    pub type_unknowns: Vec<TypeSlotId>,
    pub required_types: Vec<bool>,
    pub types_solved: bool,
    pub diagnostics: Vec<Diagnostic>,
}

impl Mir {
    pub(crate) fn node(
        &mut self,
        module: ModuleId,
        location: Location,
        kind: HirKind,
        children: Vec<Edge>,
    ) -> HirId {
        assert_eq!(
            self.hir.len(),
            self.ty_slots.len(),
            "syntax slots precede inference-only slots"
        );
        let resolution = matches!(
            kind,
            HirKind::Variable(_)
                | HirKind::StaticPath(_)
                | HirKind::PatternName(_)
                | HirKind::Field
                | HirKind::MethodTarget
        )
        .then(|| {
            let id = ResolveSlotId(
                self.resolve_slots
                    .len()
                    .try_into()
                    .expect("resolve slot capacity"),
            );
            self.resolve_slots.push(ResolveState::Pending);
            id
        });
        let id = HirId(self.hir.len().try_into().expect("HIR capacity"));
        self.hir.push(HirNode {
            module,
            origin: None,
            location,
            kind,
            children,
            resolution,
        });
        self.ty_slots.push(TypeState::Unknown);
        id
    }

    /// Clone Pass 1 + Pass 2 state so incremental callers can extend a closed
    /// symbol snapshot without re-parsing or re-resolving base modules.
    /// CST payloads are omitted on cloned `ModuleState::Source` entries.
    pub fn clone_symbol_snapshot(&self) -> Self {
        assert!(
            !self.types_solved && self.type_terms.is_empty(),
            "symbol snapshot must be taken before type_resolve"
        );
        let modules = self
            .modules
            .iter()
            .map(|m| Module {
                native: m.native.clone(),
                name: m.name.clone(),
                kind: m.kind,
                state: match &m.state {
                    ModuleState::Unloaded => ModuleState::Unloaded,
                    ModuleState::Source {
                        source,
                        syntax_valid,
                        body,
                        ..
                    } => ModuleState::Source {
                        source: *source,
                        syntax_valid: *syntax_valid,
                        cst: CstData::default(),
                        body: *body,
                    },
                    ModuleState::Data { body } => ModuleState::Data { body: *body },
                    ModuleState::Unavailable(msg) => ModuleState::Unavailable(msg.clone()),
                },
                imports: m.imports.clone(),
            })
            .collect();
        Self {
            sources: self.sources.clone(),
            modules,
            roots: self.roots.clone(),
            imports: self.imports.clone(),
            hir: self.hir.clone(),
            resolve_slots: self.resolve_slots.clone(),
            symbols: self.symbols.clone(),
            scopes: self.scopes.clone(),
            hir_scopes: self.hir_scopes.clone(),
            hir_symbols: self.hir_symbols.clone(),
            module_scopes: self.module_scopes.clone(),
            exports: self.exports.clone(),
            resolve_conflicts: self.resolve_conflicts.clone(),
            resolution_facts: self.resolution_facts.clone(),
            symbols_closed: self.symbols_closed,
            ty_slots: self.ty_slots.clone(),
            static_binding_nodes: self.static_binding_nodes.clone(),
            diagnostics: self.diagnostics.clone(),
            ..Self::default()
        }
    }

    /// A read-only dump: never resolves a name, shortens a proxy or evaluates code.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        writeln!(
            out,
            "mir modules={} hir={} resolve_slots={} ty_slots={} symbols_closed={} types_solved={}",
            self.modules.len(),
            self.hir.len(),
            self.resolve_slots.len(),
            self.ty_slots.len(),
            self.symbols_closed,
            self.types_solved
        )
        .unwrap();
        writeln!(out, "roots {:?}", self.roots).unwrap();
        for (id, module) in self.modules.iter().enumerate() {
            let state = match &module.state {
                ModuleState::Unloaded => "unloaded".into(),
                ModuleState::Data { body } => {
                    format!("data (static export: data: Value) contract={body:?}")
                }
                ModuleState::Unavailable(message) => format!("unavailable {message:?}"),
                ModuleState::Source { source, body, .. } => {
                    format!("source {source:?} CST attached body={body:?}")
                }
            };
            writeln!(out, "module {id} {:?}: {state}", module.name).unwrap();
        }
        for (id, edge) in self.imports.iter().enumerate() {
            writeln!(
                out,
                "import {id} {:?} {:?} => {:?} syntax={:?}",
                edge.owner, edge.request, edge.target, edge.syntax
            )
            .unwrap();
        }
        for (id, scope) in self.scopes.iter().enumerate() {
            writeln!(out, "scope {id} {scope:?}").unwrap();
        }
        for (id, symbol) in self.symbols.iter().enumerate() {
            writeln!(out, "symbol {id} {symbol:?}").unwrap();
        }
        for (id, conflict) in self.resolve_conflicts.iter().enumerate() {
            writeln!(out, "resolve-conflict {id} {conflict:?}").unwrap();
        }
        for (task, dependency) in &self.resolution_facts.waiting {
            writeln!(out, "resolve-wait {task:?} => {dependency:?}").unwrap();
        }
        for (id, namespace) in self.resolution_facts.namespaces.iter().enumerate() {
            if let Some(namespace) = namespace {
                writeln!(out, "namespace {id} => {namespace:?}").unwrap();
            }
        }
        for (id, constructor) in self.resolution_facts.constructors.iter().enumerate() {
            if let Some(constructor) = constructor {
                writeln!(out, "constructor {id} => {constructor}").unwrap();
            }
        }
        for (id, constructor) in self
            .resolution_facts
            .constructor_namespaces
            .iter()
            .enumerate()
        {
            if let Some(constructor) = constructor {
                writeln!(out, "constructor-namespace {id} => {constructor}").unwrap();
            }
        }
        if !self.type_substitution.nodes.is_empty() {
            writeln!(
                out,
                "type-substitution-parameters {:?}",
                self.type_substitution.parameters
            )
            .unwrap();
            for (id, node) in self.type_substitution.nodes.iter().enumerate() {
                writeln!(out, "type-substitution {id} {node:?}").unwrap();
            }
        }
        for (id, term) in self.type_terms.iter().enumerate() {
            writeln!(out, "type-term {id} {term:?}").unwrap();
        }
        for definition in &self.type_definitions {
            writeln!(out, "type-definition {definition:?}").unwrap();
        }
        for (id, parser) in self.regex_parsers.iter().enumerate() {
            writeln!(out, "regex-parser {id} {parser:?}").unwrap();
        }
        for (id, check) in self.construction_checks.iter().enumerate() {
            writeln!(out, "construction-check {id} {check:?}").unwrap();
        }
        for (node, target) in self.value_adjustments.iter().enumerate() {
            if let Some(target) = target {
                writeln!(
                    out,
                    "value-adjustment {node} {:?}",
                    self.ty_slots[target.index()]
                )
                .unwrap();
            }
        }
        for (node, target) in self.callable_boundaries.iter().enumerate() {
            if let Some(target) = target {
                writeln!(
                    out,
                    "callable-boundary {node} {target:?} => {:?}",
                    self.ty_slots[target.index()]
                )
                .unwrap();
            }
        }
        for (node, boundary) in self.propagation_boundaries.iter().enumerate() {
            if let Some(boundary) = boundary {
                writeln!(out, "propagation-boundary {node} {boundary:?}").unwrap();
            }
        }
        for (id, bound) in self.bound_requirements.iter().enumerate() {
            writeln!(out, "bound {id} {bound:?}").unwrap();
        }
        for implementation in &self.trait_implementations {
            writeln!(out, "trait-impl {implementation:?}").unwrap();
        }
        for (id, evidence) in self.evidence.iter().enumerate() {
            writeln!(out, "evidence {id} {evidence:?}").unwrap();
        }
        for (id, adapter) in self.parse_adapters.iter().enumerate() {
            writeln!(out, "parse-adapter {id} {adapter:?}").unwrap();
        }
        for (id, parameters) in self.symbol_generics.iter().enumerate() {
            if !parameters.is_empty() {
                writeln!(out, "symbol-generics {id} {parameters:?}").unwrap();
            }
        }
        for (id, arguments) in self.type_instances.iter().enumerate() {
            if !arguments.is_empty() {
                writeln!(out, "type-instance {id} {arguments:?}").unwrap();
            }
        }
        for (id, instance) in self.generic_instances.iter().enumerate() {
            writeln!(out, "generic-instance {id} {instance:?}").unwrap();
        }
        for (id, reference) in self.generic_references.iter().enumerate() {
            if let Some(reference) = reference {
                writeln!(out, "generic-reference {id} {reference:?}").unwrap();
            }
        }
        for (id, instance) in self.implementation_instances.iter().enumerate() {
            if let Some(instance) = instance {
                writeln!(out, "implementation-instance {id} {instance:?}").unwrap();
            }
        }
        for (id, ty) in self.types.iter().enumerate() {
            writeln!(out, "type {id} {ty:?}").unwrap();
        }
        for (id, layout) in self.type_layouts.iter().enumerate() {
            if let Some(layout) = layout {
                writeln!(out, "type-layout {id} {layout:?}").unwrap();
            }
        }
        for (id, selection) in self.member_selections.iter().enumerate() {
            if let Some(selection) = selection {
                writeln!(out, "member-selection {id} {selection:?}").unwrap();
            }
        }
        for (id, fact) in self.value_materializations.iter().enumerate() {
            if let Some(fact) = fact {
                writeln!(out, "value-materialization {id} {fact:?}").unwrap();
            }
        }
        for (id, scheme) in self.type_schemes.iter().enumerate() {
            writeln!(out, "type-scheme {id} {scheme:?}").unwrap();
        }
        for (id, node) in self.scheme_nodes.iter().enumerate() {
            writeln!(out, "scheme-node {id} {node:?}").unwrap();
        }
        for (id, conflict) in self.type_conflicts.iter().enumerate() {
            writeln!(out, "type-conflict {id} {conflict:?}").unwrap();
        }
        for (id, slot) in self.symbol_types.iter().enumerate() {
            writeln!(
                out,
                "symbol-type {id} {slot:?} => {:?}",
                self.ty_slots[slot.index()]
            )
            .unwrap();
        }
        writeln!(out, "type-unknowns {:?}", self.type_unknowns).unwrap();
        for (id, node) in self.hir.iter().enumerate() {
            writeln!(
                out,
                "hir {id} {:?} {:?} {:?} edges={:?} resolve={:?} ty={:?}",
                node.module,
                node.location,
                node.kind,
                node.children,
                node.resolution
                    .map(|slot| (slot, &self.resolve_slots[slot.index()])),
                self.ty_slots[id]
            )
            .unwrap();
            if let Some(origin) = node.origin {
                writeln!(out, "hir-origin {id} {:?} {origin:?}", node.module).unwrap();
            }
        }
        for diagnostic in &self.diagnostics {
            writeln!(out, "diagnostic {diagnostic:?}").unwrap();
        }
        out
    }
}
