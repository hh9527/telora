//! Direct lowering of `std::meta::Module` (e.g., JSON HIR DSL or `quote!` output)
//! into unsolved `Mir` HIR nodes without any Telora source-text roundtrip.

use crate::mir::{
    Edge, HirId, HirKind, Mir, ModuleId, Role, TypeOperation,
};
use crate::source::{Diagnostic, Location, SourceId, TextRange};
use crate::syntax::kinds::{
    BinaryOperator, BindingKind, BlameAction, DeclaredInitializerKind, UnaryOperator,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MetaLoc {
    pub source: String,
    pub start: i64,
    pub end: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct MetaSym {
    #[serde(default)]
    pub module: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum MetaTypeKind {
    Struct,
    Newtype,
    Enum,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum MetaTypeRef {
    SelfType,
    Named((MetaSym, Vec<MetaTypeRef>)),
    Param(String),
    Tuple(Vec<MetaTypeRef>),
    Array(Box<MetaTypeRef>),
    Option(Box<MetaTypeRef>),
    Result((Box<MetaTypeRef>, Box<MetaTypeRef>)),
    Map((Box<MetaTypeRef>, Box<MetaTypeRef>)),
    Dict(Box<MetaTypeRef>),
    Record(Vec<(String, MetaTypeRef)>),
    Fn((Vec<MetaTypeRef>, Box<MetaTypeRef>)),
    Int,
    Float,
    String,
    Bool,
    Bytes,
    Unit,
    Never,
    Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum MetaAttrArg {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    Ident(String),
    Path(Vec<String>),
    ExprRef(String),
    List(Vec<MetaAttrArg>),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaAttrInstance {
    pub attr: MetaSym,
    #[serde(default)]
    pub args: Vec<MetaAttrArg>,
    #[serde(default)]
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaFieldDecl {
    pub name: String,
    pub ty: MetaTypeRef,
    #[serde(default)]
    pub attrs: Vec<MetaAttrInstance>,
    #[serde(default)]
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaVariantDecl {
    pub name: String,
    #[serde(default)]
    pub payload: Option<MetaTypeRef>,
    #[serde(default)]
    pub attrs: Vec<MetaAttrInstance>,
    #[serde(default)]
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaTypeDecl {
    pub sym: MetaSym,
    pub kind: MetaTypeKind,
    #[serde(default = "default_true")]
    pub is_pub: bool,
    #[serde(default)]
    pub type_params: Vec<String>,
    #[serde(default)]
    pub fields: Vec<MetaFieldDecl>,
    #[serde(default)]
    pub variants: Vec<MetaVariantDecl>,
    #[serde(default)]
    pub attrs: Vec<MetaAttrInstance>,
    #[serde(default)]
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MetaImplBound {
    pub param: String,
    pub trait_sym: MetaSym,
}

fn decode_hex_bytes(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err("meta::Expr::LitBytes expects an even-length hex string".into());
    }
    let bs = hex.as_bytes();
    let mut out = Vec::with_capacity(bs.len() / 2);
    for pair in bs.chunks_exact(2) {
        let s = std::str::from_utf8(pair)
            .map_err(|_| "meta::Expr::LitBytes contains non-ASCII character".to_owned())?;
        let b = u8::from_str_radix(s, 16)
            .map_err(|_| format!("meta::Expr::LitBytes contains invalid hex byte `{s}`"))?;
        out.push(b);
    }
    Ok(out)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum MetaExpr {
    Var(String),
    SelfField(String),
    Call((Box<MetaExpr>, Vec<MetaExpr>)),
    MethodCall((Box<MetaExpr>, String, Vec<MetaExpr>)),
    MethodCallGeneric((Box<MetaExpr>, String, Vec<MetaTypeRef>, Vec<MetaExpr>)),
    AssocCall((MetaTypeRef, String, Vec<MetaTypeRef>, Vec<MetaExpr>)),
    RecordUpdate((Box<MetaExpr>, Vec<(String, MetaExpr)>)),
    FieldAccess((Box<MetaExpr>, String)),
    Binary((String, Box<MetaExpr>, Box<MetaExpr>)),
    If((Box<MetaExpr>, Box<MetaExpr>, Box<MetaExpr>)),
    SymRef((MetaSym, Vec<MetaExpr>)),
    TraitMethod((MetaSym, String, Vec<MetaTypeRef>, Vec<MetaExpr>)),
    Lambda((Vec<String>, Box<MetaExpr>)),
    Let((String, Box<MetaExpr>, Box<MetaExpr>)),
    Block((Vec<(String, MetaExpr)>, Box<MetaExpr>)),
    Match((Box<MetaExpr>, Vec<(String, Vec<String>, MetaExpr)>)),
    LitInt(i64),
    LitFloat(f64),
    LitString(String),
    LitBytes(String),
    LitBool(bool),
    LitUnit,
    ArrayLit(Vec<MetaExpr>),
    TupleLit(Vec<MetaExpr>),
    DictLit(Vec<(String, MetaExpr)>),
    RecordLit((MetaSym, Vec<(String, MetaExpr)>)),
    RawExprRef(String),
    Spanned((MetaLoc, Box<MetaExpr>)),
    Unary((String, Box<MetaExpr>)),
    Fail((String, Vec<MetaExpr>)),
    Index((Box<MetaExpr>, Box<MetaExpr>)),
    TupleProj((Box<MetaExpr>, i64)),
    TypeAscription((Box<MetaExpr>, MetaTypeRef)),
    Try(Box<MetaExpr>),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaImplMethod {
    pub name: String,
    pub body: MetaExpr,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaInherentMethod {
    pub name: String,
    #[serde(default = "default_true")]
    pub is_pub: bool,
    #[serde(default)]
    pub type_params: Vec<String>,
    #[serde(default)]
    pub type_param_bounds: Vec<MetaImplBound>,
    pub signature: MetaTypeRef,
    pub body: MetaExpr,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaDefDecl {
    pub name: String,
    #[serde(default = "default_true")]
    pub is_pub: bool,
    #[serde(default)]
    pub type_params: Vec<String>,
    #[serde(default)]
    pub ty: Option<MetaTypeRef>,
    pub body: MetaExpr,
    #[serde(default)]
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaInherentImplDecl {
    pub target: MetaTypeRef,
    #[serde(default)]
    pub type_params: Vec<String>,
    #[serde(default)]
    pub bounds: Vec<MetaImplBound>,
    #[serde(default)]
    pub methods: Vec<MetaInherentMethod>,
    #[serde(default)]
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MetaTraitImplDecl {
    pub trait_sym: MetaSym,
    pub target: MetaTypeRef,
    #[serde(default)]
    pub type_params: Vec<String>,
    #[serde(default)]
    pub bounds: Vec<MetaImplBound>,
    #[serde(default)]
    pub methods: Vec<MetaImplMethod>,
    #[serde(default)]
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MetaModule {
    #[serde(default)]
    pub types: Vec<MetaTypeDecl>,
    #[serde(default)]
    pub defs: Vec<MetaDefDecl>,
    #[serde(default)]
    pub inherent_impls: Vec<MetaInherentImplDecl>,
    #[serde(default)]
    pub trait_impls: Vec<MetaTraitImplDecl>,
}

impl MetaModule {
    /// Collect every distinct external module name referenced by `MetaSym` nodes
    /// (excluding empty module names and `current_module`).
    pub fn referenced_modules(&self, current_module: &str) -> BTreeSet<String> {
        let mut modules = BTreeSet::new();
        let mut syms = BTreeSet::new();
        collect_module_refs(self, current_module, &mut modules, &mut syms);
        modules
    }
}

fn record_sym(
    sym: &MetaSym,
    current_module: &str,
    modules: &mut BTreeSet<String>,
    syms: &mut BTreeSet<(String, String)>,
) {
    if !sym.module.is_empty() && sym.module != current_module {
        modules.insert(sym.module.clone());
        let head = sym.name.split("::").next().unwrap_or(&sym.name);
        syms.insert((sym.module.clone(), head.to_owned()));
    }
}

fn collect_attr_refs(
    attr: &MetaAttrInstance,
    current_module: &str,
    modules: &mut BTreeSet<String>,
    syms: &mut BTreeSet<(String, String)>,
) {
    record_sym(&attr.attr, current_module, modules, syms);
}

fn collect_type_refs(
    ty: &MetaTypeRef,
    current_module: &str,
    modules: &mut BTreeSet<String>,
    syms: &mut BTreeSet<(String, String)>,
) {
    match ty {
        MetaTypeRef::Named((sym, args)) => {
            record_sym(sym, current_module, modules, syms);
            for arg in args {
                collect_type_refs(arg, current_module, modules, syms);
            }
        }
        MetaTypeRef::Tuple(items) => {
            for item in items {
                collect_type_refs(item, current_module, modules, syms);
            }
        }
        MetaTypeRef::Array(inner) | MetaTypeRef::Option(inner) | MetaTypeRef::Dict(inner) => {
            collect_type_refs(inner, current_module, modules, syms);
        }
        MetaTypeRef::Result((a, b)) | MetaTypeRef::Map((a, b)) => {
            collect_type_refs(a, current_module, modules, syms);
            collect_type_refs(b, current_module, modules, syms);
        }
        MetaTypeRef::Record(fields) => {
            for (_, fty) in fields {
                collect_type_refs(fty, current_module, modules, syms);
            }
        }
        MetaTypeRef::Fn((params, ret)) => {
            for p in params {
                collect_type_refs(p, current_module, modules, syms);
            }
            collect_type_refs(ret, current_module, modules, syms);
        }
        MetaTypeRef::Value => {
            modules.insert("std/value".to_owned());
            syms.insert(("std/value".to_owned(), "Value".to_owned()));
        }
        _ => {}
    }
}

fn collect_expr_refs(
    expr: &MetaExpr,
    current_module: &str,
    modules: &mut BTreeSet<String>,
    syms: &mut BTreeSet<(String, String)>,
) {
    match expr {
        MetaExpr::Var(_)
        | MetaExpr::SelfField(_)
        | MetaExpr::LitInt(_)
        | MetaExpr::LitFloat(_)
        | MetaExpr::LitString(_)
        | MetaExpr::LitBytes(_)
        | MetaExpr::LitBool(_)
        | MetaExpr::LitUnit
        | MetaExpr::RawExprRef(_) => {}
        MetaExpr::Call((callee, args)) => {
            collect_expr_refs(callee, current_module, modules, syms);
            for arg in args {
                collect_expr_refs(arg, current_module, modules, syms);
            }
        }
        MetaExpr::MethodCall((recv, _, args)) => {
            collect_expr_refs(recv, current_module, modules, syms);
            for arg in args {
                collect_expr_refs(arg, current_module, modules, syms);
            }
        }
        MetaExpr::MethodCallGeneric((recv, _, tys, args)) => {
            collect_expr_refs(recv, current_module, modules, syms);
            for ty in tys {
                collect_type_refs(ty, current_module, modules, syms);
            }
            for arg in args {
                collect_expr_refs(arg, current_module, modules, syms);
            }
        }
        MetaExpr::AssocCall((recv_ty, _, tys, args)) => {
            collect_type_refs(recv_ty, current_module, modules, syms);
            for ty in tys {
                collect_type_refs(ty, current_module, modules, syms);
            }
            for arg in args {
                collect_expr_refs(arg, current_module, modules, syms);
            }
        }
        MetaExpr::RecordUpdate((base, fields)) => {
            collect_expr_refs(base, current_module, modules, syms);
            for (_, v) in fields {
                collect_expr_refs(v, current_module, modules, syms);
            }
        }
        MetaExpr::FieldAccess((recv, _))
        | MetaExpr::Unary((_, recv))
        | MetaExpr::TupleProj((recv, _))
        | MetaExpr::Spanned((_, recv))
        | MetaExpr::Try(recv) => {
            collect_expr_refs(recv, current_module, modules, syms);
        }
        MetaExpr::TypeAscription((val, ty)) => {
            collect_expr_refs(val, current_module, modules, syms);
            collect_type_refs(ty, current_module, modules, syms);
        }
        MetaExpr::Binary((_, l, r)) | MetaExpr::Index((l, r)) => {
            collect_expr_refs(l, current_module, modules, syms);
            collect_expr_refs(r, current_module, modules, syms);
        }
        MetaExpr::If((c, t, e)) => {
            collect_expr_refs(c, current_module, modules, syms);
            collect_expr_refs(t, current_module, modules, syms);
            collect_expr_refs(e, current_module, modules, syms);
        }
        MetaExpr::SymRef((sym, args)) => {
            record_sym(sym, current_module, modules, syms);
            for arg in args {
                collect_expr_refs(arg, current_module, modules, syms);
            }
        }
        MetaExpr::TraitMethod((sym, _, tys, args)) => {
            record_sym(sym, current_module, modules, syms);
            for ty in tys {
                collect_type_refs(ty, current_module, modules, syms);
            }
            for arg in args {
                collect_expr_refs(arg, current_module, modules, syms);
            }
        }
        MetaExpr::Lambda((_, body)) => collect_expr_refs(body, current_module, modules, syms),
        MetaExpr::Let((_, val, body)) => {
            collect_expr_refs(val, current_module, modules, syms);
            collect_expr_refs(body, current_module, modules, syms);
        }
        MetaExpr::Block((lets, tail)) => {
            for (_, v) in lets {
                collect_expr_refs(v, current_module, modules, syms);
            }
            collect_expr_refs(tail, current_module, modules, syms);
        }
        MetaExpr::Match((scrut, arms)) => {
            collect_expr_refs(scrut, current_module, modules, syms);
            for (ctor, _, body) in arms {
                if let Some((mod_part, rest)) = ctor.split_once("::")
                    && mod_part.contains('/')
                    && let Some(first_sym) = rest.split("::").next()
                    && !first_sym.is_empty()
                {
                    record_sym(
                        &MetaSym {
                            module: mod_part.to_owned(),
                            name: first_sym.to_owned(),
                        },
                        current_module,
                        modules,
                        syms,
                    );
                }
                collect_expr_refs(body, current_module, modules, syms);
            }
        }
        MetaExpr::ArrayLit(items) | MetaExpr::TupleLit(items) => {
            for item in items {
                collect_expr_refs(item, current_module, modules, syms);
            }
        }
        MetaExpr::DictLit(fields) => {
            for (_, v) in fields {
                collect_expr_refs(v, current_module, modules, syms);
            }
        }
        MetaExpr::RecordLit((sym, fields)) => {
            record_sym(sym, current_module, modules, syms);
            for (_, v) in fields {
                collect_expr_refs(v, current_module, modules, syms);
            }
        }
        MetaExpr::Fail((_, subjects)) => {
            for s in subjects {
                collect_expr_refs(s, current_module, modules, syms);
            }
        }
    }
}

fn collect_module_refs(
    meta: &MetaModule,
    current_module: &str,
    modules: &mut BTreeSet<String>,
    syms: &mut BTreeSet<(String, String)>,
) {
    for td in &meta.types {
        for a in &td.attrs {
            collect_attr_refs(a, current_module, modules, syms);
        }
        for f in &td.fields {
            collect_type_refs(&f.ty, current_module, modules, syms);
            for a in &f.attrs {
                collect_attr_refs(a, current_module, modules, syms);
            }
        }
        for v in &td.variants {
            if let Some(p) = &v.payload {
                collect_type_refs(p, current_module, modules, syms);
            }
            for a in &v.attrs {
                collect_attr_refs(a, current_module, modules, syms);
            }
        }
    }
    for def in &meta.defs {
        if let Some(ty) = &def.ty {
            collect_type_refs(ty, current_module, modules, syms);
        }
        collect_expr_refs(&def.body, current_module, modules, syms);
    }
    for imp in &meta.inherent_impls {
        collect_type_refs(&imp.target, current_module, modules, syms);
        for b in &imp.bounds {
            record_sym(&b.trait_sym, current_module, modules, syms);
        }
        for m in &imp.methods {
            for b in &m.type_param_bounds {
                record_sym(&b.trait_sym, current_module, modules, syms);
            }
            collect_type_refs(&m.signature, current_module, modules, syms);
            collect_expr_refs(&m.body, current_module, modules, syms);
        }
    }
    for imp in &meta.trait_impls {
        record_sym(&imp.trait_sym, current_module, modules, syms);
        collect_type_refs(&imp.target, current_module, modules, syms);
        for b in &imp.bounds {
            record_sym(&b.trait_sym, current_module, modules, syms);
        }
        for m in &imp.methods {
            collect_expr_refs(&m.body, current_module, modules, syms);
        }
    }
}

struct MetaLower<'a> {
    mir: &'a mut Mir,
    module: ModuleId,
    default_source: SourceId,
    current_module_name: String,
    mod_aliases: BTreeMap<String, String>,
    sym_aliases: BTreeMap<(String, String), String>,
    errors: Vec<Diagnostic>,
}

impl<'a> MetaLower<'a> {
    fn resolve_loc(&self, loc: Option<&MetaLoc>, fallback: Location) -> Location {
        let Some(loc) = loc else {
            return fallback;
        };
        let source_id = self
            .mir
            .sources
            .files()
            .find(|f| f.name.as_ref() == loc.source)
            .map(|f| f.id())
            .unwrap_or(self.default_source);
        let text = self.mir.sources.get(source_id).text();
        let max_len = text.byte_len() as i64;
        let start = loc.start.clamp(0, max_len) as u32;
        let end = loc.end.clamp(start as i64, max_len) as u32;
        if TextRange::new(start, end).is_ok() {
            Location {
                source: source_id,
                start,
                end,
            }
        } else {
            fallback
        }
    }

    fn zero_loc(&self) -> Location {
        Location {
            source: self.default_source,
            start: 0,
            end: 0,
        }
    }

    fn node(&mut self, loc: Location, kind: HirKind, children: Vec<Edge>) -> HirId {
        self.mir.node(self.module, loc, kind, children)
    }

    fn export_marker(&mut self, loc: Location, local_name: &str, public_name: &str) -> HirId {
        let name_node = self.node(loc, HirKind::Name(public_name.to_owned()), vec![]);
        let val_node = self.node(loc, HirKind::Variable(local_name.to_owned()), vec![]);
        self.node(
            loc,
            HirKind::Binding {
                kind: BindingKind::Export,
                initializer: None,
                imported: Some(local_name.to_owned()),
            },
            vec![
                Edge {
                    role: Role::Name,
                    node: name_node,
                },
                Edge {
                    role: Role::Value,
                    node: val_node,
                },
            ],
        )
    }

    fn sym_path_node(&mut self, loc: Location, sym: &MetaSym) -> HirId {
        let mut parts = sym.name.split("::");
        let head_name = parts.next().unwrap_or(&sym.name);
        let mut acc = if sym.module.is_empty() || sym.module == self.current_module_name {
            self.node(loc, HirKind::Variable(head_name.to_owned()), vec![])
        } else if let Some(alias) = self
            .sym_aliases
            .get(&(sym.module.clone(), head_name.to_owned()))
            .cloned()
        {
            self.node(loc, HirKind::Variable(alias), vec![])
        } else if let Some(mod_alias) = self.mod_aliases.get(&sym.module).cloned() {
            let recv = self.node(loc, HirKind::Variable(mod_alias), vec![]);
            let name = self.node(loc, HirKind::Name(head_name.to_owned()), vec![]);
            self.node(
                loc,
                HirKind::Field,
                vec![
                    Edge {
                        role: Role::Receiver,
                        node: recv,
                    },
                    Edge {
                        role: Role::Name,
                        node: name,
                    },
                ],
            )
        } else {
            self.node(loc, HirKind::Variable(head_name.to_owned()), vec![])
        };
        for field in parts {
            let name = self.node(loc, HirKind::Name(field.to_owned()), vec![]);
            acc = self.node(
                loc,
                HirKind::Field,
                vec![
                    Edge {
                        role: Role::Receiver,
                        node: acc,
                    },
                    Edge {
                        role: Role::Name,
                        node: name,
                    },
                ],
            );
        }
        acc
    }

    fn lower_type_term(&mut self, ty: &MetaTypeRef, loc: Location) -> HirId {
        match ty {
            MetaTypeRef::SelfType => self.node(loc, HirKind::Variable("Self".into()), vec![]),
            MetaTypeRef::Int => self.node(loc, HirKind::Variable("Int".into()), vec![]),
            MetaTypeRef::Float => self.node(loc, HirKind::Variable("Float".into()), vec![]),
            MetaTypeRef::String => self.node(loc, HirKind::Variable("String".into()), vec![]),
            MetaTypeRef::Bool => self.node(loc, HirKind::Variable("Bool".into()), vec![]),
            MetaTypeRef::Bytes => self.node(loc, HirKind::Variable("Bytes".into()), vec![]),
            MetaTypeRef::Unit => self.node(loc, HirKind::TypeOperation(TypeOperation::Unit), vec![]),
            MetaTypeRef::Never => self.node(loc, HirKind::Variable("Never".into()), vec![]),
            MetaTypeRef::Value => {
                let sym = MetaSym {
                    module: "std/value".into(),
                    name: "Value".into(),
                };
                self.sym_path_node(loc, &sym)
            }
            MetaTypeRef::Param(name) => self.node(loc, HirKind::Variable(name.clone()), vec![]),
            MetaTypeRef::Named((sym, args)) => {
                let head = self.sym_path_node(loc, sym);
                if args.is_empty() {
                    head
                } else {
                    let mut children = vec![Edge {
                        role: Role::Callee,
                        node: head,
                    }];
                    for a in args {
                        let an = self.lower_type_syntax(a, loc);
                        children.push(Edge {
                            role: Role::Argument,
                            node: an,
                        });
                    }
                    self.node(loc, HirKind::Call, children)
                }
            }
            MetaTypeRef::Tuple(items) => {
                if items.is_empty() {
                    self.node(loc, HirKind::TypeOperation(TypeOperation::Unit), vec![])
                } else {
                    let children = items
                        .iter()
                        .map(|item| {
                            let n = self.lower_type_syntax(item, loc);
                            Edge {
                                role: Role::Argument,
                                node: n,
                            }
                        })
                        .collect();
                    self.node(loc, HirKind::TypeOperation(TypeOperation::Tuple), children)
                }
            }
            MetaTypeRef::Array(inner) => self.lower_named_type_call("Array", &[inner], loc),
            MetaTypeRef::Option(inner) => self.lower_named_type_call("Option", &[inner], loc),
            MetaTypeRef::Dict(inner) => self.lower_named_type_call("Dict", &[inner], loc),
            MetaTypeRef::Result((ok, err)) => self.lower_named_type_call("Result", &[ok, err], loc),
            MetaTypeRef::Map((k, v)) => self.lower_named_type_call("Map", &[k, v], loc),
            MetaTypeRef::Fn((params, ret)) => {
                let mut children: Vec<Edge> = params
                    .iter()
                    .map(|p| Edge {
                        role: Role::Argument,
                        node: self.lower_type_syntax(p, loc),
                    })
                    .collect();
                let ret_n = self.lower_type_syntax(ret, loc);
                children.push(Edge {
                    role: Role::Argument,
                    node: ret_n,
                });
                self.node(
                    loc,
                    HirKind::TypeOperation(TypeOperation::Function),
                    children,
                )
            }
            MetaTypeRef::Record(fields) => {
                let mut children = Vec::with_capacity(fields.len() * 2);
                for (name, fty) in fields {
                    children.push(Edge {
                        role: Role::Name,
                        node: self.node(loc, HirKind::Name(name.clone()), vec![]),
                    });
                    children.push(Edge {
                        role: Role::Argument,
                        node: self.lower_type_syntax(fty, loc),
                    });
                }
                self.node(
                    loc,
                    HirKind::TypeOperation(TypeOperation::Record),
                    children,
                )
            }
        }
    }

    fn lower_named_type_call(&mut self, name: &str, args: &[&MetaTypeRef], loc: Location) -> HirId {
        let callee = self.node(loc, HirKind::Variable(name.to_owned()), vec![]);
        let mut children = vec![Edge {
            role: Role::Callee,
            node: callee,
        }];
        for a in args {
            let n = self.lower_type_syntax(a, loc);
            children.push(Edge {
                role: Role::Argument,
                node: n,
            });
        }
        self.node(loc, HirKind::Call, children)
    }

    fn lower_type_syntax(&mut self, ty: &MetaTypeRef, loc: Location) -> HirId {
        let operand = self.lower_type_term(ty, loc);
        self.node(
            loc,
            HirKind::TypeSyntax,
            vec![Edge {
                role: Role::Operand,
                node: operand,
            }],
        )
    }

    fn lower_attr_arg(&mut self, arg: &MetaAttrArg, loc: Location) -> HirId {
        match arg {
            MetaAttrArg::Int(v) => self.node(loc, HirKind::Int(*v), vec![]),
            MetaAttrArg::Float(v) => self.node(loc, HirKind::Float(*v), vec![]),
            MetaAttrArg::String(s) => self.node(loc, HirKind::String(s.clone()), vec![]),
            MetaAttrArg::Bool(b) => {
                self.node(loc, HirKind::Variable(if *b { "True" } else { "False" }.into()), vec![])
            }
            MetaAttrArg::Ident(id) => self.node(loc, HirKind::Variable(id.clone()), vec![]),
            MetaAttrArg::Path(parts) => self.node(loc, HirKind::StaticPath(parts.clone()), vec![]),
            MetaAttrArg::List(items) => {
                let children = items
                    .iter()
                    .map(|i| Edge {
                        role: Role::Item,
                        node: self.lower_attr_arg(i, loc),
                    })
                    .collect();
                self.node(loc, HirKind::Array, children)
            }
            MetaAttrArg::ExprRef(raw) => {
                self.errors.push(Diagnostic::error(
                    format!("ExprRef attribute argument `{raw}` is not supported in direct MetaModule lowering"),
                    loc,
                ));
                self.node(loc, HirKind::Missing, vec![])
            }
        }
    }

    fn lower_decorator(&mut self, attr: &MetaAttrInstance, fallback: Location) -> HirId {
        let loc = self.resolve_loc(attr.loc.as_ref(), fallback);
        let callee = self.sym_path_node(loc, &attr.attr);
        let mut children = vec![Edge {
            role: Role::Callee,
            node: callee,
        }];
        for arg in &attr.args {
            let n = self.lower_attr_arg(arg, loc);
            children.push(Edge {
                role: Role::Argument,
                node: n,
            });
        }
        self.node(
            loc,
            HirKind::Decorator {
                configured: !attr.args.is_empty(),
            },
            children,
        )
    }

    fn lower_type_params(
        &mut self,
        params: &[String],
        bounds: &[MetaImplBound],
        loc: Location,
    ) -> Vec<Edge> {
        let mut out = Vec::with_capacity(params.len());
        for param in params {
            let name = self.node(loc, HirKind::Name(param.clone()), vec![]);
            let mut children = vec![Edge {
                role: Role::Name,
                node: name,
            }];
            for bound in bounds {
                if bound.param == *param {
                    let b = self.sym_path_node(loc, &bound.trait_sym);
                    children.push(Edge {
                        role: Role::Bound,
                        node: b,
                    });
                }
            }
            let tp = self.node(loc, HirKind::TypeParameter, children);
            out.push(Edge {
                role: Role::TypeParameter,
                node: tp,
            });
        }
        out
    }

    fn lower_type_decl(&mut self, decl: &MetaTypeDecl) -> Vec<HirId> {
        let loc = self.resolve_loc(decl.loc.as_ref(), self.zero_loc());
        let name_node = self.node(loc, HirKind::Name(decl.sym.name.clone()), vec![]);
        let mut children = vec![Edge {
            role: Role::Name,
            node: name_node,
        }];
        children.extend(self.lower_type_params(&decl.type_params, &[], loc));
        for attr in &decl.attrs {
            let d = self.lower_decorator(attr, loc);
            children.push(Edge {
                role: Role::Decorator,
                node: d,
            });
        }
        let (initializer, value) = match decl.kind {
            MetaTypeKind::Struct => {
                let mut members = Vec::with_capacity(decl.fields.len());
                for field in &decl.fields {
                    let floc = self.resolve_loc(field.loc.as_ref(), loc);
                    let mut mchildren = Vec::new();
                    for attr in &field.attrs {
                        mchildren.push(Edge {
                            role: Role::Decorator,
                            node: self.lower_decorator(attr, floc),
                        });
                    }
                    let ann = self.lower_type_syntax(&field.ty, floc);
                    mchildren.push(Edge {
                        role: Role::Annotation,
                        node: ann,
                    });
                    let m = self.node(
                        floc,
                        HirKind::TypeMember {
                            name: field.name.clone(),
                            nullary: false,
                        },
                        mchildren,
                    );
                    members.push(Edge {
                        role: Role::Field,
                        node: m,
                    });
                }
                (
                    DeclaredInitializerKind::Struct,
                    self.node(loc, HirKind::TypeOperation(TypeOperation::Struct), members),
                )
            }
            MetaTypeKind::Newtype => {
                let payload_ty = decl
                    .fields
                    .first()
                    .map(|f| self.lower_type_syntax(&f.ty, loc))
                    .unwrap_or_else(|| self.node(loc, HirKind::Missing, vec![]));
                let m = self.node(
                    loc,
                    HirKind::TypeMember {
                        name: "payload".into(),
                        nullary: false,
                    },
                    vec![Edge {
                        role: Role::Annotation,
                        node: payload_ty,
                    }],
                );
                (
                    DeclaredInitializerKind::Newtype,
                    self.node(
                        loc,
                        HirKind::TypeOperation(TypeOperation::Newtype),
                        vec![Edge {
                            role: Role::Field,
                            node: m,
                        }],
                    ),
                )
            }
            MetaTypeKind::Enum => {
                let mut members = Vec::with_capacity(decl.variants.len());
                for var in &decl.variants {
                    let vloc = self.resolve_loc(var.loc.as_ref(), loc);
                    let mut mchildren = Vec::new();
                    for attr in &var.attrs {
                        mchildren.push(Edge {
                            role: Role::Decorator,
                            node: self.lower_decorator(attr, vloc),
                        });
                    }
                    let nullary = var.payload.is_none();
                    if let Some(payload) = &var.payload {
                        let ann = self.lower_type_syntax(payload, vloc);
                        mchildren.push(Edge {
                            role: Role::Annotation,
                            node: ann,
                        });
                    }
                    let m = self.node(
                        vloc,
                        HirKind::TypeMember {
                            name: var.name.clone(),
                            nullary,
                        },
                        mchildren,
                    );
                    members.push(Edge {
                        role: Role::Field,
                        node: m,
                    });
                }
                (
                    DeclaredInitializerKind::Enum,
                    self.node(loc, HirKind::TypeOperation(TypeOperation::Enum), members),
                )
            }
        };
        children.push(Edge {
            role: Role::Value,
            node: value,
        });
        let binding = self.node(
            loc,
            HirKind::Binding {
                kind: BindingKind::Type,
                initializer: Some(initializer),
                imported: None,
            },
            children,
        );
        let mut out = vec![binding];
        if decl.is_pub {
            out.push(self.export_marker(loc, &decl.sym.name, &decl.sym.name));
        }
        out
    }

    fn lower_def_decl(&mut self, decl: &MetaDefDecl) -> Vec<HirId> {
        let explicit_loc = decl.loc.as_ref().map(|l| self.resolve_loc(Some(l), self.zero_loc()));
        let loc = explicit_loc.unwrap_or_else(|| self.zero_loc());
        let body = self.lower_expr(&decl.body, loc);
        let decl_loc = explicit_loc.unwrap_or_else(|| self.mir.hir[body.index()].location);
        let name_node = self.node(decl_loc, HirKind::Name(decl.name.clone()), vec![]);
        let mut children = vec![Edge {
            role: Role::Name,
            node: name_node,
        }];
        children.extend(self.lower_type_params(&decl.type_params, &[], decl_loc));
        if let Some(ty) = &decl.ty {
            let ann = self.lower_type_term(ty, decl_loc);
            children.push(Edge {
                role: Role::Annotation,
                node: ann,
            });
        }
        children.push(Edge {
            role: Role::Value,
            node: body,
        });
        let binding = self.node(
            decl_loc,
            HirKind::Binding {
                kind: BindingKind::Def,
                initializer: None,
                imported: None,
            },
            children,
        );
        let mut out = vec![binding];
        if decl.is_pub {
            out.push(self.export_marker(decl_loc, &decl.name, &decl.name));
        }
        out
    }

    fn lower_inherent_impl(&mut self, imp: &MetaInherentImplDecl) -> HirId {
        let loc = self.resolve_loc(imp.loc.as_ref(), self.zero_loc());
        let name_node = self.node(
            loc,
            HirKind::Name(format!("\0inherent_impl_{}_{}", loc.start, self.mir.hir.len())),
            vec![],
        );
        let mut children = vec![Edge {
            role: Role::Name,
            node: name_node,
        }];
        children.extend(self.lower_type_params(&imp.type_params, &imp.bounds, loc));
        let target_ann = self.lower_type_term(&imp.target, loc);
        children.push(Edge {
            role: Role::Annotation,
            node: target_ann,
        });
        let self_name = self.node(loc, HirKind::Name("Self".into()), vec![]);
        let self_val = self.lower_type_term(&imp.target, loc);
        let self_alias = self.node(
            loc,
            HirKind::Binding {
                kind: BindingKind::Type,
                initializer: None,
                imported: None,
            },
            vec![
                Edge {
                    role: Role::Name,
                    node: self_name,
                },
                Edge {
                    role: Role::Value,
                    node: self_val,
                },
            ],
        );
        let mut block_children = vec![Edge {
            role: Role::Binding,
            node: self_alias,
        }];
        for m in &imp.methods {
            let mname = self.node(loc, HirKind::Name(m.name.clone()), vec![]);
            let mut mchildren = vec![Edge {
                role: Role::Name,
                node: mname,
            }];
            mchildren.extend(self.lower_type_params(&m.type_params, &m.type_param_bounds, loc));
            let sig = self.lower_type_term(&m.signature, loc);
            mchildren.push(Edge {
                role: Role::Annotation,
                node: sig,
            });
            let body = self.lower_expr(&m.body, loc);
            mchildren.push(Edge {
                role: Role::Value,
                node: body,
            });
            let mb = self.node(
                loc,
                HirKind::Binding {
                    kind: BindingKind::Def,
                    initializer: None,
                    imported: None,
                },
                mchildren,
            );
            block_children.push(Edge {
                role: if m.is_pub {
                    Role::PublicMember
                } else {
                    Role::PrivateMember
                },
                node: mb,
            });
        }
        let block = self.node(loc, HirKind::Block, block_children);
        children.push(Edge {
            role: Role::Value,
            node: block,
        });
        self.node(
            loc,
            HirKind::Binding {
                kind: BindingKind::InherentImpl,
                initializer: None,
                imported: None,
            },
            children,
        )
    }

    fn lower_trait_impl(&mut self, imp: &MetaTraitImplDecl) -> HirId {
        let loc = self.resolve_loc(imp.loc.as_ref(), self.zero_loc());
        let name_node = self.node(
            loc,
            HirKind::Name(format!("\0trait_impl_{}_{}", loc.start, self.mir.hir.len())),
            vec![],
        );
        let mut children = vec![Edge {
            role: Role::Name,
            node: name_node,
        }];
        children.extend(self.lower_type_params(&imp.type_params, &imp.bounds, loc));
        let callee = self.sym_path_node(loc, &imp.trait_sym);
        let target = self.lower_type_term(&imp.target, loc);
        let ann = self.node(
            loc,
            HirKind::Call,
            vec![
                Edge {
                    role: Role::Callee,
                    node: callee,
                },
                Edge {
                    role: Role::Argument,
                    node: target,
                },
            ],
        );
        children.push(Edge {
            role: Role::Annotation,
            node: ann,
        });
        let self_name = self.node(loc, HirKind::Name("Self".into()), vec![]);
        let self_val = self.lower_type_term(&imp.target, loc);
        let self_alias = self.node(
            loc,
            HirKind::Binding {
                kind: BindingKind::Type,
                initializer: None,
                imported: None,
            },
            vec![
                Edge {
                    role: Role::Name,
                    node: self_name,
                },
                Edge {
                    role: Role::Value,
                    node: self_val,
                },
            ],
        );
        let mut fields = Vec::with_capacity(imp.methods.len());
        for m in &imp.methods {
            let fname = self.node(loc, HirKind::Name(m.name.clone()), vec![]);
            let fval = self.lower_expr(&m.body, loc);
            let field = self.node(
                loc,
                HirKind::DictField,
                vec![
                    Edge {
                        role: Role::Name,
                        node: fname,
                    },
                    Edge {
                        role: Role::Value,
                        node: fval,
                    },
                ],
            );
            fields.push(Edge {
                role: Role::Field,
                node: field,
            });
        }
        let dict = self.node(loc, HirKind::Dict, fields);
        let body = self.node(
            loc,
            HirKind::Block,
            vec![
                Edge {
                    role: Role::Binding,
                    node: self_alias,
                },
                Edge {
                    role: Role::Result,
                    node: dict,
                },
            ],
        );
        children.push(Edge {
            role: Role::Value,
            node: body,
        });
        self.node(
            loc,
            HirKind::Binding {
                kind: BindingKind::Impl,
                initializer: None,
                imported: None,
            },
            children,
        )
    }

    fn lower_dict_fields(&mut self, fields: &[(String, MetaExpr)], loc: Location) -> HirId {
        let edges = fields
            .iter()
            .map(|(k, v)| {
                let name = self.node(loc, HirKind::Name(k.clone()), vec![]);
                let val = self.lower_expr(v, loc);
                let df = self.node(
                    loc,
                    HirKind::DictField,
                    vec![
                        Edge {
                            role: Role::Name,
                            node: name,
                        },
                        Edge {
                            role: Role::Value,
                            node: val,
                        },
                    ],
                );
                Edge {
                    role: Role::Field,
                    node: df,
                }
            })
            .collect();
        self.node(loc, HirKind::Dict, edges)
    }

    fn lower_expr(&mut self, expr: &MetaExpr, loc: Location) -> HirId {
        match expr {
            MetaExpr::Spanned((mloc, inner)) => {
                let inner_loc = self.resolve_loc(Some(mloc), loc);
                self.lower_expr(inner, inner_loc)
            }
            MetaExpr::Var(name) => self.node(loc, HirKind::Variable(name.clone()), vec![]),
            MetaExpr::SelfField(field) => {
                let recv = self.node(loc, HirKind::Variable("self".into()), vec![]);
                let name = self.node(loc, HirKind::Name(field.clone()), vec![]);
                self.node(
                    loc,
                    HirKind::Field,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: recv,
                        },
                        Edge {
                            role: Role::Name,
                            node: name,
                        },
                    ],
                )
            }
            MetaExpr::Call((callee, args)) => {
                let mut children = vec![Edge {
                    role: Role::Callee,
                    node: self.lower_expr(callee, loc),
                }];
                for arg in args {
                    children.push(Edge {
                        role: Role::Argument,
                        node: self.lower_expr(arg, loc),
                    });
                }
                self.node(loc, HirKind::Call, children)
            }
            MetaExpr::MethodCall((recv, method, args)) => {
                let r = self.lower_expr(recv, loc);
                let n = self.node(loc, HirKind::Name(method.clone()), vec![]);
                let target = self.node(
                    loc,
                    HirKind::MethodTarget,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: r,
                        },
                        Edge {
                            role: Role::Name,
                            node: n,
                        },
                    ],
                );
                let mut children = vec![Edge {
                    role: Role::Callee,
                    node: target,
                }];
                for arg in args {
                    children.push(Edge {
                        role: Role::Argument,
                        node: self.lower_expr(arg, loc),
                    });
                }
                self.node(loc, HirKind::Call, children)
            }
            MetaExpr::MethodCallGeneric((recv, method, type_args, args)) => {
                let r = self.lower_expr(recv, loc);
                let n = self.node(loc, HirKind::Name(method.clone()), vec![]);
                let target = self.node(
                    loc,
                    HirKind::MethodTarget,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: r,
                        },
                        Edge {
                            role: Role::Name,
                            node: n,
                        },
                    ],
                );
                let callee = if type_args.is_empty() {
                    target
                } else {
                    let mut ta_children = vec![Edge {
                        role: Role::Callee,
                        node: target,
                    }];
                    for ty in type_args {
                        ta_children.push(Edge {
                            role: Role::Argument,
                            node: self.lower_type_syntax(ty, loc),
                        });
                    }
                    self.node(loc, HirKind::TypeApply, ta_children)
                };
                let mut children = vec![Edge {
                    role: Role::Callee,
                    node: callee,
                }];
                for arg in args {
                    children.push(Edge {
                        role: Role::Argument,
                        node: self.lower_expr(arg, loc),
                    });
                }
                self.node(loc, HirKind::Call, children)
            }
            MetaExpr::AssocCall((recv_ty, method, type_args, args)) => {
                let r = self.lower_type_term(recv_ty, loc);
                let n = self.node(loc, HirKind::Name(method.clone()), vec![]);
                let target = self.node(
                    loc,
                    HirKind::Field,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: r,
                        },
                        Edge {
                            role: Role::Name,
                            node: n,
                        },
                    ],
                );
                let callee = if type_args.is_empty() {
                    target
                } else {
                    let mut ta_children = vec![Edge {
                        role: Role::Callee,
                        node: target,
                    }];
                    for ty in type_args {
                        ta_children.push(Edge {
                            role: Role::Argument,
                            node: self.lower_type_syntax(ty, loc),
                        });
                    }
                    self.node(loc, HirKind::TypeApply, ta_children)
                };
                let mut children = vec![Edge {
                    role: Role::Callee,
                    node: callee,
                }];
                for arg in args {
                    children.push(Edge {
                        role: Role::Argument,
                        node: self.lower_expr(arg, loc),
                    });
                }
                self.node(loc, HirKind::Call, children)
            }
            MetaExpr::RecordUpdate((base, fields)) => {
                let left = self.lower_expr(base, loc);
                let right = self.lower_dict_fields(fields, loc);
                self.node(
                    loc,
                    HirKind::Binary(BinaryOperator::StructUpdate),
                    vec![
                        Edge {
                            role: Role::Left,
                            node: left,
                        },
                        Edge {
                            role: Role::Right,
                            node: right,
                        },
                    ],
                )
            }
            MetaExpr::FieldAccess((recv, field)) => {
                let r = self.lower_expr(recv, loc);
                let n = self.node(loc, HirKind::Name(field.clone()), vec![]);
                self.node(
                    loc,
                    HirKind::Field,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: r,
                        },
                        Edge {
                            role: Role::Name,
                            node: n,
                        },
                    ],
                )
            }
            MetaExpr::Binary((op, lhs, rhs)) => {
                let Some(bin_op) = parse_binary_op(op) else {
                    self.errors.push(Diagnostic::error(
                        format!("unknown binary operator `{op}` in MetaModule"),
                        loc,
                    ));
                    return self.node(loc, HirKind::Missing, vec![]);
                };
                let l = self.lower_expr(lhs, loc);
                let r = self.lower_expr(rhs, loc);
                self.node(
                    loc,
                    HirKind::Binary(bin_op),
                    vec![
                        Edge {
                            role: Role::Left,
                            node: l,
                        },
                        Edge {
                            role: Role::Right,
                            node: r,
                        },
                    ],
                )
            }
            MetaExpr::Unary((op, inner)) => {
                let Some(un_op) = parse_unary_op(op) else {
                    self.errors.push(Diagnostic::error(
                        format!("unknown unary operator `{op}` in MetaModule"),
                        loc,
                    ));
                    return self.node(loc, HirKind::Missing, vec![]);
                };
                let operand = self.lower_expr(inner, loc);
                self.node(
                    loc,
                    HirKind::Unary(un_op),
                    vec![Edge {
                        role: Role::Operand,
                        node: operand,
                    }],
                )
            }
            MetaExpr::If((cond, then_e, else_e)) => {
                let c = self.lower_expr(cond, loc);
                let t_res = self.lower_expr(then_e, loc);
                let t_blk = self.node(
                    self.mir.hir[t_res.index()].location,
                    HirKind::Block,
                    vec![Edge {
                        role: Role::Result,
                        node: t_res,
                    }],
                );
                let e_res = self.lower_expr(else_e, loc);
                let e_blk = self.node(
                    self.mir.hir[e_res.index()].location,
                    HirKind::Block,
                    vec![Edge {
                        role: Role::Result,
                        node: e_res,
                    }],
                );
                self.node(
                    loc,
                    HirKind::If,
                    vec![
                        Edge {
                            role: Role::Condition,
                            node: c,
                        },
                        Edge {
                            role: Role::Then,
                            node: t_blk,
                        },
                        Edge {
                            role: Role::Else,
                            node: e_blk,
                        },
                    ],
                )
            }
            MetaExpr::SymRef((sym, args)) => {
                let head = self.sym_path_node(loc, sym);
                if args.is_empty() {
                    head
                } else {
                    let mut children = vec![Edge {
                        role: Role::Callee,
                        node: head,
                    }];
                    for arg in args {
                        children.push(Edge {
                            role: Role::Argument,
                            node: self.lower_expr(arg, loc),
                        });
                    }
                    self.node(loc, HirKind::Call, children)
                }
            }
            MetaExpr::TraitMethod((trait_sym, method, type_args, args)) => {
                let trait_head = self.sym_path_node(loc, trait_sym);
                let receiver = if type_args.is_empty() {
                    trait_head
                } else {
                    let mut c = vec![Edge {
                        role: Role::Callee,
                        node: trait_head,
                    }];
                    for ty in type_args {
                        c.push(Edge {
                            role: Role::Argument,
                            node: self.lower_type_syntax(ty, loc),
                        });
                    }
                    self.node(loc, HirKind::Call, c)
                };
                let name = self.node(loc, HirKind::Name(method.clone()), vec![]);
                let callee = self.node(
                    loc,
                    HirKind::Field,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: receiver,
                        },
                        Edge {
                            role: Role::Name,
                            node: name,
                        },
                    ],
                );
                let mut children = vec![Edge {
                    role: Role::Callee,
                    node: callee,
                }];
                for arg in args {
                    children.push(Edge {
                        role: Role::Argument,
                        node: self.lower_expr(arg, loc),
                    });
                }
                self.node(loc, HirKind::Call, children)
            }
            MetaExpr::Lambda((params, body)) => {
                let mut children = Vec::with_capacity(params.len() + 2);
                for p in params {
                    let pname = self.node(loc, HirKind::Name(p.clone()), vec![]);
                    let pnode = self.node(
                        loc,
                        HirKind::Parameter,
                        vec![Edge {
                            role: Role::Name,
                            node: pname,
                        }],
                    );
                    children.push(Edge {
                        role: Role::Parameter,
                        node: pnode,
                    });
                }
                let ret_slot = self.node(loc, HirKind::ReturnType, vec![]);
                children.push(Edge {
                    role: Role::ReturnType,
                    node: ret_slot,
                });
                let body_res = self.lower_expr(body, loc);
                let body_blk = self.node(
                    self.mir.hir[body_res.index()].location,
                    HirKind::Block,
                    vec![Edge {
                        role: Role::Result,
                        node: body_res,
                    }],
                );
                children.push(Edge {
                    role: Role::Body,
                    node: body_blk,
                });
                self.node(loc, HirKind::Closure, children)
            }
            MetaExpr::Let((name, val, body)) => {
                let v = self.lower_expr(val, loc);
                let n = self.node(loc, HirKind::Name(name.clone()), vec![]);
                let binding = self.node(
                    loc,
                    HirKind::Binding {
                        kind: BindingKind::Let,
                        initializer: None,
                        imported: None,
                    },
                    vec![
                        Edge {
                            role: Role::Name,
                            node: n,
                        },
                        Edge {
                            role: Role::Value,
                            node: v,
                        },
                    ],
                );
                let res = self.lower_expr(body, loc);
                self.node(
                    loc,
                    HirKind::Block,
                    vec![
                        Edge {
                            role: Role::Binding,
                            node: binding,
                        },
                        Edge {
                            role: Role::Result,
                            node: res,
                        },
                    ],
                )
            }
            MetaExpr::Block((lets, tail)) => {
                let mut children = Vec::with_capacity(lets.len() + 1);
                for (name, val) in lets {
                    let v = self.lower_expr(val, loc);
                    let vloc = self.mir.hir[v.index()].location;
                    let n = self.node(vloc, HirKind::Name(name.clone()), vec![]);
                    let binding = self.node(
                        vloc,
                        HirKind::Binding {
                            kind: BindingKind::Let,
                            initializer: None,
                            imported: None,
                        },
                        vec![
                            Edge {
                                role: Role::Name,
                                node: n,
                            },
                            Edge {
                                role: Role::Value,
                                node: v,
                            },
                        ],
                    );
                    children.push(Edge {
                        role: Role::Binding,
                        node: binding,
                    });
                }
                let res = self.lower_expr(tail, loc);
                children.push(Edge {
                    role: Role::Result,
                    node: res,
                });
                self.node(loc, HirKind::Block, children)
            }
            MetaExpr::Match((scrut, arms)) => {
                let mut children = vec![Edge {
                    role: Role::Value,
                    node: self.lower_expr(scrut, loc),
                }];
                for (ctor, bindings, body) in arms {
                    let pat = self.lower_match_pattern(ctor, bindings, loc);
                    let val = self.lower_expr(body, loc);
                    let arm = self.node(
                        loc,
                        HirKind::MatchArm { irrefutable: false },
                        vec![
                            Edge {
                                role: Role::Pattern,
                                node: pat,
                            },
                            Edge {
                                role: Role::Value,
                                node: val,
                            },
                        ],
                    );
                    children.push(Edge {
                        role: Role::Arm,
                        node: arm,
                    });
                }
                self.node(loc, HirKind::Match, children)
            }
            MetaExpr::LitInt(v) => self.node(loc, HirKind::Int(*v), vec![]),
            MetaExpr::LitFloat(v) => self.node(loc, HirKind::Float(*v), vec![]),
            MetaExpr::LitString(s) => self.node(loc, HirKind::String(s.clone()), vec![]),
            MetaExpr::LitBytes(hex) => {
                let bytes = match decode_hex_bytes(hex) {
                    Ok(b) => b,
                    Err(msg) => {
                        self.errors.push(Diagnostic::error(msg, loc));
                        vec![]
                    }
                };
                self.node(loc, HirKind::Bytes(bytes), vec![])
            }
            MetaExpr::LitBool(b) => self.node(
                loc,
                HirKind::Variable(if *b { "True" } else { "False" }.into()),
                vec![],
            ),
            MetaExpr::LitUnit => self.node(loc, HirKind::Tuple, vec![]),
            MetaExpr::ArrayLit(items) => {
                let children = items
                    .iter()
                    .map(|i| Edge {
                        role: Role::Item,
                        node: self.lower_expr(i, loc),
                    })
                    .collect();
                self.node(loc, HirKind::Array, children)
            }
            MetaExpr::TupleLit(items) => {
                let children = items
                    .iter()
                    .map(|i| Edge {
                        role: Role::Item,
                        node: self.lower_expr(i, loc),
                    })
                    .collect();
                self.node(loc, HirKind::Tuple, children)
            }
            MetaExpr::DictLit(fields) => self.lower_dict_fields(fields, loc),
            MetaExpr::RecordLit((sym, fields)) => {
                let dict = self.lower_dict_fields(fields, loc);
                if sym.name.is_empty() {
                    dict
                } else {
                    let target_term = self.sym_path_node(loc, sym);
                    let target = self.node(
                        loc,
                        HirKind::TypeSyntax,
                        vec![Edge {
                            role: Role::Operand,
                            node: target_term,
                        }],
                    );
                    self.node(
                        loc,
                        HirKind::TypeAscription,
                        vec![
                            Edge {
                                role: Role::Value,
                                node: dict,
                            },
                            Edge {
                                role: Role::Target,
                                node: target,
                            },
                        ],
                    )
                }
            }
            MetaExpr::Fail((msg, subjects)) => {
                let mut children = vec![Edge {
                    role: Role::Value,
                    node: self.node(loc, HirKind::String(msg.clone()), vec![]),
                }];
                for subj in subjects {
                    children.push(Edge {
                        role: Role::Subject,
                        node: self.lower_expr(subj, loc),
                    });
                }
                self.node(loc, HirKind::Raise(BlameAction::Fail), children)
            }
            MetaExpr::Index((recv, idx)) => {
                let r = self.lower_expr(recv, loc);
                let i = self.lower_expr(idx, loc);
                self.node(
                    loc,
                    HirKind::Index,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: r,
                        },
                        Edge {
                            role: Role::Index,
                            node: i,
                        },
                    ],
                )
            }
            MetaExpr::TupleProj((recv, idx)) => {
                if *idx < 0 {
                    self.errors.push(Diagnostic::error(
                        format!("negative tuple projection index `{idx}`"),
                        loc,
                    ));
                    return self.node(loc, HirKind::Missing, vec![]);
                }
                let r = self.lower_expr(recv, loc);
                self.node(
                    loc,
                    HirKind::TupleProjection(*idx as usize),
                    vec![Edge {
                        role: Role::Receiver,
                        node: r,
                    }],
                )
            }
            MetaExpr::TypeAscription((val, ty)) => {
                let value = self.lower_expr(val, loc);
                let target = self.lower_type_syntax(ty, loc);
                self.node(
                    loc,
                    HirKind::TypeAscription,
                    vec![
                        Edge {
                            role: Role::Value,
                            node: value,
                        },
                        Edge {
                            role: Role::Target,
                            node: target,
                        },
                    ],
                )
            }
            MetaExpr::Try(inner) => {
                let operand = self.lower_expr(inner, loc);
                self.node(
                    loc,
                    HirKind::Propagate,
                    vec![Edge {
                        role: Role::Operand,
                        node: operand,
                    }],
                )
            }
            MetaExpr::RawExprRef(raw) => {
                self.errors.push(Diagnostic::error(
                    format!("RawExprRef `{raw}` is not supported in direct MetaModule lowering"),
                    loc,
                ));
                self.node(loc, HirKind::Missing, vec![])
            }
        }
    }

    fn lower_match_pattern(&mut self, ctor: &str, bindings: &[String], loc: Location) -> HirId {
        if ctor == "_" && bindings.is_empty() {
            return self.node(loc, HirKind::Wildcard, vec![]);
        }
        if bindings.is_empty() && let Ok(v) = ctor.parse::<i64>() {
            return self.node(loc, HirKind::Int(v), vec![]);
        }
        let parts: Vec<&str> = ctor.split("::").collect();
        let (mut acc, rest_parts) = if parts.len() >= 2 && parts[0].contains('/') {
            let sym = MetaSym {
                module: parts[0].to_owned(),
                name: parts[1].to_owned(),
            };
            (self.sym_path_node(loc, &sym), &parts[2..])
        } else {
            (
                self.node(loc, HirKind::Variable(parts[0].to_owned()), vec![]),
                &parts[1..],
            )
        };
        let callee = {
            for part in rest_parts {
                let name = self.node(loc, HirKind::Name((*part).to_owned()), vec![]);
                acc = self.node(
                    loc,
                    HirKind::Field,
                    vec![
                        Edge {
                            role: Role::Receiver,
                            node: acc,
                        },
                        Edge {
                            role: Role::Name,
                            node: name,
                        },
                    ],
                );
            }
            acc
        };
        let mut children = vec![Edge {
            role: Role::Callee,
            node: callee,
        }];
        if bindings.len() == 1 {
            let p = self.node(loc, HirKind::PatternName(bindings[0].clone()), vec![]);
            children.push(Edge {
                role: Role::Pattern,
                node: p,
            });
        } else if bindings.len() > 1 {
            let items = bindings
                .iter()
                .map(|b| Edge {
                    role: Role::Item,
                    node: self.node(loc, HirKind::PatternName(b.clone()), vec![]),
                })
                .collect();
            let tup = self.node(loc, HirKind::TuplePattern, items);
            children.push(Edge {
                role: Role::Pattern,
                node: tup,
            });
        }
        self.node(loc, HirKind::ConstructorPattern, children)
    }
}

fn parse_binary_op(op: &str) -> Option<BinaryOperator> {
    Some(match op {
        "+" => BinaryOperator::Add,
        "-" => BinaryOperator::Subtract,
        "*" => BinaryOperator::Multiply,
        "/" => BinaryOperator::Divide,
        "%" => BinaryOperator::Remainder,
        "<" => BinaryOperator::LessThan,
        "<=" => BinaryOperator::LessThanOrEqual,
        ">" => BinaryOperator::GreaterThan,
        ">=" => BinaryOperator::GreaterThanOrEqual,
        "==" => BinaryOperator::Equal,
        "!=" => BinaryOperator::NotEqual,
        "&" => BinaryOperator::BitAnd,
        "|" => BinaryOperator::BitOr,
        "^" => BinaryOperator::BitXor,
        "&&" => BinaryOperator::And,
        "||" => BinaryOperator::Or,
        "<~" => BinaryOperator::StructUpdate,
        _ => return None,
    })
}

fn parse_unary_op(op: &str) -> Option<UnaryOperator> {
    Some(match op {
        "-" => UnaryOperator::Negate,
        "!" => UnaryOperator::Not,
        _ => return None,
    })
}

/// Lower a `MetaModule` directly into a module body `HirKind::Block` inside `mir`.
///
/// External `MetaSym` references automatically generate hygienic top-level
/// `BindingKind::Import` entries, so the caller does not need to emit `use` lines.
pub fn lower_meta_module(
    mir: &mut Mir,
    module: ModuleId,
    default_source: SourceId,
    meta: &MetaModule,
) -> (HirId, Vec<Diagnostic>) {
    let current_module_name = mir.modules[module.index()].name.clone();
    let mut modules = BTreeSet::new();
    let mut syms = BTreeSet::new();
    collect_module_refs(meta, &current_module_name, &mut modules, &mut syms);

    let mut mod_aliases = BTreeMap::new();
    let mut sym_aliases = BTreeMap::new();
    let mut import_bindings = Vec::new();
    let zero = Location {
        source: default_source,
        start: 0,
        end: 0,
    };

    // For multi-segment modules (`std/fmt`, `sdk/sub`), emit a hygienic namespace import.
    // For single-segment root modules (`onto_sdk`), emit selective symbol imports.
    let mut mod_idx = 0usize;
    let mut sym_idx = 0usize;
    for mod_name in &modules {
        let segments: Vec<String> = mod_name.split('/').map(ToOwned::to_owned).collect();
        if segments.len() == 1 {
            continue;
        }
        let alias = format!("__meta_m{mod_idx}");
        mod_idx += 1;
        let local_name = segments.last().unwrap().clone();
        let name_node = mir.node(module, zero, HirKind::Name(alias.clone()), vec![]);
        let path_node = mir.node(module, zero, HirKind::StaticPath(segments), vec![]);
        let binding = mir.node(
            module,
            zero,
            HirKind::Binding {
                kind: BindingKind::Import,
                initializer: None,
                imported: Some(local_name),
            },
            vec![
                Edge {
                    role: Role::Name,
                    node: name_node,
                },
                Edge {
                    role: Role::Value,
                    node: path_node,
                },
            ],
        );
        import_bindings.push(binding);
        mod_aliases.insert(mod_name.clone(), alias);
    }
    for (mod_name, sym_name) in &syms {
        let segments: Vec<String> = mod_name.split('/').map(ToOwned::to_owned).collect();
        if segments.len() != 1 {
            continue;
        }
        let alias = format!("__meta_s{sym_idx}");
        sym_idx += 1;
        let mut path = segments;
        path.push(sym_name.clone());
        let name_node = mir.node(module, zero, HirKind::Name(alias.clone()), vec![]);
        let path_node = mir.node(module, zero, HirKind::StaticPath(path), vec![]);
        let binding = mir.node(
            module,
            zero,
            HirKind::Binding {
                kind: BindingKind::Import,
                initializer: None,
                imported: Some(sym_name.clone()),
            },
            vec![
                Edge {
                    role: Role::Name,
                    node: name_node,
                },
                Edge {
                    role: Role::Value,
                    node: path_node,
                },
            ],
        );
        import_bindings.push(binding);
        sym_aliases.insert((mod_name.clone(), sym_name.clone()), alias);
    }

    let mut lower = MetaLower {
        mir,
        module,
        default_source,
        current_module_name,
        mod_aliases,
        sym_aliases,
        errors: Vec::new(),
    };
    let mut top_bindings = import_bindings;
    for td in &meta.types {
        top_bindings.extend(lower.lower_type_decl(td));
    }
    for def in &meta.defs {
        top_bindings.extend(lower.lower_def_decl(def));
    }
    for imp in &meta.inherent_impls {
        top_bindings.push(lower.lower_inherent_impl(imp));
    }
    for imp in &meta.trait_impls {
        top_bindings.push(lower.lower_trait_impl(imp));
    }
    let edges = top_bindings
        .into_iter()
        .map(|node| Edge {
            role: Role::Binding,
            node,
        })
        .collect();
    let body = lower.mir.node(module, zero, HirKind::Block, edges);
    (body, lower.errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mir::ModuleKind;
    use crate::module_resolve::{self, ModuleSpec};
    use crate::static_sources::{BUILTINS, native_module};
    use crate::{symbol_resolve, type_resolve};

    fn std_inventory(root_name: &str) -> Vec<ModuleSpec> {
        let mut inv: Vec<ModuleSpec> = BUILTINS
            .iter()
            .map(|&(name, _)| ModuleSpec {
                name: name.into(),
                kind: ModuleKind::Source,
                native: native_module(name),
                implicit_imports: if name == "std/prelude" {
                    vec![]
                } else {
                    vec!["std/prelude".into()]
                },
            })
            .collect();
        inv.push(ModuleSpec {
            name: root_name.into(),
            kind: ModuleKind::Source,
            native: None,
            implicit_imports: vec!["std/prelude".into()],
        });
        inv
    }

    fn read_builtin(_id: ModuleId, name: &str) -> Result<String, String> {
        BUILTINS
            .iter()
            .find(|(m, _)| *m == name)
            .map(|(_, t)| (*t).to_owned())
            .ok_or_else(|| format!("missing {name}"))
    }

    #[test]
    fn meta_module_json_lowers_and_seals() {
        let dsl = "price = 100\nbonus = 23\n";
        let meta_json = r#"{
            "defs": [
                {
                    "name": "answer",
                    "is_pub": true,
                    "ty": "Int",
                    "body": {
                        "Binary": [
                            "+",
                            { "Spanned": [{ "source": "pricing.dsl", "start": 8, "end": 11 }, { "LitInt": 100 }] },
                            { "Spanned": [{ "source": "pricing.dsl", "start": 20, "end": 22 }, { "LitInt": 23 }] }
                        ]
                    }
                }
            ]
        }"#;
        let meta: MetaModule = serde_json::from_str(meta_json).unwrap();
        let mut mir = module_resolve::resolve_with_meta_root(
            std_inventory("dsl_root"),
            "dsl_root",
            "pricing.dsl",
            dsl.to_owned(),
            &meta,
            read_builtin,
        );
        assert!(mir.diagnostics.is_empty(), "module diags: {:?}", mir.diagnostics);
        symbol_resolve::resolve(&mut mir);
        assert!(mir.diagnostics.is_empty(), "symbol diags: {:?}", mir.diagnostics);
        type_resolve::resolve(&mut mir);
        assert!(mir.diagnostics.is_empty(), "type diags: {:?}", mir.diagnostics);
        let export = mir
            .exports
            .iter()
            .flatten()
            .copied()
            .find(|s| mir.symbols[s.index()].name == "answer")
            .unwrap();
        assert!(mir.seal_export(export).is_ok());
    }

    #[test]
    fn meta_module_type_error_points_to_dsl_span() {
        let dsl = "rule bad_sum\n  value = \"oops\"\n";
        // "oops" starts at byte 24, end 28 (or "\"oops\"" at 23..29)
        let start = dsl.find("\"oops\"").unwrap() as i64;
        let end = start + 6;
        let meta_json = format!(
            r#"{{
                "defs": [
                    {{
                        "name": "answer",
                        "is_pub": true,
                        "ty": "Int",
                        "body": {{
                            "Spanned": [
                                {{ "source": "pricing.dsl", "start": {start}, "end": {end} }},
                                {{ "LitString": "oops" }}
                            ]
                        }}
                    }}
                ]
            }}"#
        );
        let meta: MetaModule = serde_json::from_str(&meta_json).unwrap();
        let mut mir = module_resolve::resolve_with_meta_root(
            std_inventory("dsl_root"),
            "dsl_root",
            "pricing.dsl",
            dsl.to_owned(),
            &meta,
            read_builtin,
        );
        symbol_resolve::resolve(&mut mir);
        type_resolve::resolve(&mut mir);
        assert!(!mir.diagnostics.is_empty(), "expected type mismatch diagnostic");
        let rendered = mir.sources.render(&mir.diagnostics[0]);
        assert!(
            rendered.contains("pricing.dsl:2:11") || rendered.contains("pricing.dsl:2:12"),
            "expected DSL line/col in diagnostic, got: {rendered}"
        );
    }

    #[test]
    fn meta_module_match_qualified_enum_ctor() {
        let meta_json = r#"{
            "defs": [
                {
                    "name": "answer",
                    "is_pub": true,
                    "ty": "Int",
                    "body": {
                        "Match": [
                            { "AssocCall": ["Value", "Int", [], [{ "LitInt": 42 }]] },
                            [
                                ["std/value::Value::Int", ["n"], { "Var": "n" }],
                                ["std/value::Value::None", [], { "LitInt": 0 }],
                                ["_", [], { "LitInt": -1 }]
                            ]
                        ]
                    }
                }
            ]
        }"#;
        let meta: MetaModule = serde_json::from_str(meta_json).unwrap();
        let mut mir = module_resolve::resolve_with_meta_root(
            std_inventory("dsl_root"),
            "dsl_root",
            "match.dsl",
            String::new(),
            &meta,
            read_builtin,
        );
        assert!(mir.diagnostics.is_empty(), "module diags: {:?}", mir.diagnostics);
        symbol_resolve::resolve(&mut mir);
        assert!(mir.diagnostics.is_empty(), "symbol diags: {:?}", mir.diagnostics);
        type_resolve::resolve(&mut mir);
        assert!(mir.diagnostics.is_empty(), "type diags: {:?}", mir.diagnostics);
        let export = mir
            .exports
            .iter()
            .flatten()
            .copied()
            .find(|s| mir.symbols[s.index()].name == "answer")
            .unwrap();
        assert!(mir.seal_export(export).is_ok());
    }

    #[test]
    fn meta_module_record_type_ascription_and_try_lower_and_seal() {
        let meta_json = r#"{
            "defs": [
                {
                    "name": "make_rows",
                    "is_pub": true,
                    "ty": {
                        "Fn": [
                            [{ "Record": [["score", "Int"], ["label", "String"]] }],
                            { "Record": [["label", "String"], ["score", "Int"]] }
                        ]
                    },
                    "body": {
                        "Lambda": [
                            ["row"],
                            {
                                "TypeAscription": [
                                    {
                                        "DictLit": [
                                            ["label", { "FieldAccess": [{ "Var": "row" }, "label"] }],
                                            ["score", { "FieldAccess": [{ "Var": "row" }, "score"] }]
                                        ]
                                    },
                                    { "Record": [["score", "Int"], ["label", "String"]] }
                                ]
                            }
                        ]
                    }
                },
                {
                    "name": "unwrap_add",
                    "is_pub": true,
                    "ty": {
                        "Fn": [
                            [{ "Option": "Int" }, { "Option": "Int" }],
                            { "Option": "Int" }
                        ]
                    },
                    "body": {
                        "Lambda": [
                            ["a", "b"],
                            {
                                "AssocCall": [
                                    { "Option": "Int" },
                                    "Some",
                                    [],
                                    [{
                                        "Binary": [
                                            "+",
                                            { "Try": { "Var": "a" } },
                                            { "Try": { "Var": "b" } }
                                        ]
                                    }]
                                ]
                            }
                        ]
                    }
                },
                {
                    "name": "try_result",
                    "is_pub": true,
                    "ty": {
                        "Fn": [
                            [{ "Result": ["Int", "String"] }],
                            { "Result": ["Int", "String"] }
                        ]
                    },
                    "body": {
                        "Lambda": [
                            ["r"],
                            {
                                "AssocCall": [
                                    { "Result": ["Int", "String"] },
                                    "Ok",
                                    [],
                                    [{
                                        "Binary": [
                                            "+",
                                            { "Try": { "Var": "r" } },
                                            { "LitInt": 1 }
                                        ]
                                    }]
                                ]
                            }
                        ]
                    }
                }
            ]
        }"#;
        let meta: MetaModule = serde_json::from_str(meta_json).unwrap();
        let mut mir = module_resolve::resolve_with_meta_root(
            std_inventory("dsl_root"),
            "dsl_root",
            "records.dsl",
            String::new(),
            &meta,
            read_builtin,
        );
        assert!(mir.diagnostics.is_empty(), "module diags: {:?}", mir.diagnostics);
        symbol_resolve::resolve(&mut mir);
        assert!(mir.diagnostics.is_empty(), "symbol diags: {:?}", mir.diagnostics);
        type_resolve::resolve(&mut mir);
        assert!(mir.diagnostics.is_empty(), "type diags: {:?}", mir.diagnostics);
        for name in ["make_rows", "unwrap_add", "try_result"] {
            let export = mir
                .exports
                .iter()
                .flatten()
                .copied()
                .find(|s| mir.symbols[s.index()].name == name)
                .unwrap();
            assert!(mir.seal_export(export).is_ok(), "failed sealing {name}");
        }
    }

    #[test]
    fn meta_module_multi_file_dsl_sources_preserve_distinct_spans() {
        let schema_src = "type Item = { price: Int }\n";
        let query_src = "let bad: Int = \"oops\"\n";
        let oops_start = query_src.find("\"oops\"").unwrap() as i64;
        let oops_end = oops_start + 6;
        let meta_json = format!(
            r#"{{
                "defs": [
                    {{
                        "name": "good",
                        "is_pub": true,
                        "ty": "Int",
                        "body": {{
                            "Spanned": [
                                {{ "source": "schema.dari", "start": 0, "end": 10 }},
                                {{ "LitInt": 7 }}
                            ]
                        }}
                    }},
                    {{
                        "name": "bad",
                        "is_pub": true,
                        "ty": "Int",
                        "body": {{
                            "Spanned": [
                                {{ "source": "query.dari", "start": {oops_start}, "end": {oops_end} }},
                                {{ "LitString": "oops" }}
                            ]
                        }}
                    }}
                ]
            }}"#
        );
        let meta: MetaModule = serde_json::from_str(&meta_json).unwrap();
        let mut meta_map = BTreeMap::new();
        meta_map.insert(
            "dsl_root".to_owned(),
            ("schema.dari".to_owned(), String::new(), &meta),
        );
        let mut extra_sources = BTreeMap::new();
        extra_sources.insert("schema.dari".to_owned(), schema_src.to_owned());
        extra_sources.insert("query.dari".to_owned(), query_src.to_owned());

        let mut mir = module_resolve::resolve_with_meta_modules_and_sources(
            std_inventory("dsl_root"),
            &["dsl_root".to_owned()],
            meta_map,
            &extra_sources,
            read_builtin,
        );
        assert!(mir.diagnostics.is_empty(), "module diags: {:?}", mir.diagnostics);
        symbol_resolve::resolve(&mut mir);
        type_resolve::resolve(&mut mir);
        assert!(!mir.diagnostics.is_empty(), "expected type error in query.dari");
        let rendered = mir.sources.render(&mir.diagnostics[0]);
        assert!(
            rendered.contains("query.dari:1:16"),
            "expected query.dari:1:16 span in diagnostic, got: {rendered}"
        );
        assert!(
            rendered.contains("type mismatch"),
            "expected type mismatch in diagnostic, got: {rendered}"
        );
    }
}
