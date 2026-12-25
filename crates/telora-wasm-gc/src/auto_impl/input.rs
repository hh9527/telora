use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{
    AutoImplAttrUse, AutoImplRecord, AutoImplSite, AutoInherentRecord, HirId, HirKind, Mir,
    ResolveState, Role, SymbolId, SymbolKind, TypeConstructor, TypeId, TypeOperation, TypeState,
};
use telora_core::source::{Location, TextRange};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaLoc {
    pub source: String,
    pub start: i64,
    pub end: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaSym {
    pub module: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub enum MetaTypeKind {
    Struct,
    Newtype,
    Enum,
}

#[derive(Clone, Debug, Serialize)]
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

#[derive(Clone, Debug, Serialize)]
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

#[derive(Clone, Debug, Serialize)]
pub struct MetaAttrInstance {
    pub attr: MetaSym,
    pub args: Vec<MetaAttrArg>,
    pub loc: MetaLoc,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetaFieldDecl {
    pub name: String,
    pub ty: MetaTypeRef,
    pub attrs: Vec<MetaAttrInstance>,
    pub loc: MetaLoc,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetaVariantDecl {
    pub name: String,
    pub payload: Option<MetaTypeRef>,
    pub attrs: Vec<MetaAttrInstance>,
    pub loc: MetaLoc,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetaTypeDecl {
    pub sym: MetaSym,
    pub kind: MetaTypeKind,
    pub type_params: Vec<String>,
    pub fields: Vec<MetaFieldDecl>,
    pub variants: Vec<MetaVariantDecl>,
    pub attrs: Vec<MetaAttrInstance>,
    pub loc: MetaLoc,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetaAutoImplInput {
    pub target: MetaTypeDecl,
    pub trait_sym: MetaSym,
    pub trait_attrs: Vec<MetaAttrInstance>,
}

pub fn meta_loc(mir: &Mir, loc: Location) -> MetaLoc {
    MetaLoc {
        source: mir.sources.get(loc.source).name.to_string(),
        start: i64::from(loc.start),
        end: i64::from(loc.end),
    }
}

pub fn meta_sym(mir: &Mir, symbol: SymbolId) -> MetaSym {
    let info = &mir.symbols[symbol.index()];
    let module = info
        .module
        .map(|m| mir.modules[m.index()].name.clone())
        .unwrap_or_default();
    MetaSym {
        module,
        name: info.name.clone(),
    }
}

pub fn meta_type_ref(mir: &Mir, ty: TypeId) -> MetaTypeRef {
    let resolved = &mir.types[ty.index()];
    match &resolved.constructor {
        TypeConstructor::Int => MetaTypeRef::Int,
        TypeConstructor::Float => MetaTypeRef::Float,
        TypeConstructor::String => MetaTypeRef::String,
        TypeConstructor::Bool => MetaTypeRef::Bool,
        TypeConstructor::Bytes => MetaTypeRef::Bytes,
        TypeConstructor::Tuple if resolved.arguments.is_empty() => MetaTypeRef::Unit,
        TypeConstructor::Tuple => MetaTypeRef::Tuple(
            resolved
                .arguments
                .iter()
                .map(|&a| meta_type_ref(mir, a))
                .collect(),
        ),
        TypeConstructor::Array => {
            let elem = resolved
                .arguments
                .first()
                .map(|&a| meta_type_ref(mir, a))
                .unwrap_or(MetaTypeRef::Unit);
            MetaTypeRef::Array(Box::new(elem))
        }
        TypeConstructor::Option => {
            let elem = resolved
                .arguments
                .first()
                .map(|&a| meta_type_ref(mir, a))
                .unwrap_or(MetaTypeRef::Unit);
            MetaTypeRef::Option(Box::new(elem))
        }
        TypeConstructor::Result => {
            let ok = resolved
                .arguments
                .first()
                .map(|&a| meta_type_ref(mir, a))
                .unwrap_or(MetaTypeRef::Unit);
            let err = resolved
                .arguments
                .get(1)
                .map(|&a| meta_type_ref(mir, a))
                .unwrap_or(MetaTypeRef::Unit);
            MetaTypeRef::Result((Box::new(ok), Box::new(err)))
        }
        TypeConstructor::Dict => {
            // Column maps store [V, K] internally.
            let val = resolved
                .arguments
                .first()
                .map(|&a| meta_type_ref(mir, a))
                .unwrap_or(MetaTypeRef::Unit);
            let key = resolved.arguments.get(1).copied();
            if key.is_none_or(|k| mir.types[k.index()].constructor == TypeConstructor::String) {
                MetaTypeRef::Dict(Box::new(val))
            } else {
                MetaTypeRef::Map((Box::new(meta_type_ref(mir, key.unwrap())), Box::new(val)))
            }
        }
        TypeConstructor::Record(fields) => MetaTypeRef::Record(
            fields
                .iter()
                .zip(&resolved.arguments)
                .map(|(name, &a)| (name.clone(), meta_type_ref(mir, a)))
                .collect(),
        ),
        TypeConstructor::Function => {
            if let Some((&ret, params)) = resolved.arguments.split_last() {
                MetaTypeRef::Fn((
                    params.iter().map(|&p| meta_type_ref(mir, p)).collect(),
                    Box::new(meta_type_ref(mir, ret)),
                ))
            } else {
                MetaTypeRef::Unit
            }
        }
        TypeConstructor::Never => MetaTypeRef::Never,
        TypeConstructor::Parameter(sym) => MetaTypeRef::Param(mir.symbols[sym.index()].name.clone()),
        TypeConstructor::Nominal(sym) => {
            let info = &mir.symbols[sym.index()];
            let is_std_value = info.name == "Value"
                && info
                    .module
                    .is_some_and(|m| mir.modules[m.index()].name == "std/value");
            if is_std_value && resolved.arguments.is_empty() {
                MetaTypeRef::Value
            } else {
                MetaTypeRef::Named((
                    meta_sym(mir, *sym),
                    resolved
                        .arguments
                        .iter()
                        .filter(|&&a| {
                            !matches!(
                                mir.types[a.index()].constructor,
                                TypeConstructor::TypeIndex(_)
                            )
                        })
                        .map(|&a| meta_type_ref(mir, a))
                        .collect(),
                ))
            }
        }
        _ => MetaTypeRef::Unit,
    }
}

fn slot_to_type_ref(mir: &Mir, slot: telora_core::mir::TypeSlotId) -> Option<MetaTypeRef> {
    match mir.ty_slots.get(slot.index()) {
        Some(TypeState::Known(id)) => Some(meta_type_ref(mir, *id)),
        _ => None,
    }
}

fn slice_source(mir: &Mir, loc: Location) -> Result<String, String> {
    let range = TextRange::new(loc.start, loc.end)
        .map_err(|e| format!("invalid source span for attribute argument: {e}"))?;
    mir.sources
        .get(loc.source)
        .text()
        .slice(range)
        .map(|s| s.into_owned())
        .map_err(|e| format!("out-of-bounds source slice for attribute argument: {e}"))
}

fn extract_path_parts(mir: &Mir, node: HirId) -> Option<Vec<String>> {
    match &mir.hir[node.index()].kind {
        HirKind::Variable(name) => Some(vec![name.clone()]),
        HirKind::StaticPath(parts) => Some(parts.clone()),
        HirKind::Field | HirKind::MethodTarget => {
            let recv = mir.hir[node.index()]
                .children
                .iter()
                .find(|e| e.role == Role::Receiver)
                .map(|e| e.node)?;
            let name_node = mir.hir[node.index()]
                .children
                .iter()
                .find(|e| e.role == Role::Name)
                .map(|e| e.node)?;
            let HirKind::Name(field) = &mir.hir[name_node.index()].kind else {
                return None;
            };
            let mut parts = extract_path_parts(mir, recv)?;
            parts.push(field.clone());
            Some(parts)
        }
        _ => None,
    }
}

fn extract_attr_arg(mir: &Mir, node: HirId, is_expr_ref: bool) -> Result<MetaAttrArg, String> {
    let hir = &mir.hir[node.index()];
    if is_expr_ref {
        return slice_source(mir, hir.location).map(MetaAttrArg::ExprRef);
    }
    match &hir.kind {
        HirKind::Int(v) => Ok(MetaAttrArg::Int(*v)),
        HirKind::Float(v) => Ok(MetaAttrArg::Float(*v)),
        HirKind::String(s) => Ok(MetaAttrArg::String(s.clone())),
        HirKind::Variable(name) => {
            if matches!(
                mir.member_selections.get(node.index()),
                Some(Some(telora_core::mir::MemberSelection::Boolean(_)))
            ) || matches!(name.as_str(), "True" | "False")
            {
                let b = name == "True"
                    || matches!(
                        mir.member_selections.get(node.index()),
                        Some(Some(telora_core::mir::MemberSelection::Boolean(true)))
                    );
                Ok(MetaAttrArg::Bool(b))
            } else {
                Ok(MetaAttrArg::Ident(name.clone()))
            }
        }
        HirKind::StaticPath(_) | HirKind::Field | HirKind::MethodTarget => {
            if let Some(Some(telora_core::mir::MemberSelection::Boolean(b))) =
                mir.member_selections.get(node.index())
            {
                return Ok(MetaAttrArg::Bool(*b));
            }
            let parts = extract_path_parts(mir, node).unwrap_or_default();
            if parts.len() == 1 {
                Ok(MetaAttrArg::Ident(parts[0].clone()))
            } else {
                Ok(MetaAttrArg::Path(parts))
            }
        }
        HirKind::Array => {
            let mut items = Vec::new();
            for edge in &hir.children {
                if edge.role == Role::Item {
                    items.push(extract_attr_arg(mir, edge.node, false)?);
                }
            }
            Ok(MetaAttrArg::List(items))
        }
        _ => slice_source(mir, hir.location).map(MetaAttrArg::ExprRef),
    }
}

pub fn build_auto_impl_input(
    mir: &Mir,
    record: &AutoImplRecord,
) -> Result<MetaAutoImplInput, String> {
    build_auto_input_parts(
        mir,
        record.target_symbol,
        record.trait_symbol,
        &record.attr_uses,
        record.location,
    )
}

pub fn build_auto_inherent_input(
    mir: &Mir,
    record: &AutoInherentRecord,
) -> Result<MetaAutoImplInput, String> {
    build_auto_input_parts(
        mir,
        record.target_symbol,
        record.trait_symbol,
        &record.attr_uses,
        record.location,
    )
}

fn build_auto_input_parts(
    mir: &Mir,
    target_symbol: SymbolId,
    trait_symbol: SymbolId,
    attr_uses: &[AutoImplAttrUse],
    location: Location,
) -> Result<MetaAutoImplInput, String> {
    let target_def = mir
        .type_definitions
        .iter()
        .find(|def| def.symbol == target_symbol)
        .ok_or_else(|| {
            format!(
                "AutoImpl target `{}` has no type definition",
                mir.symbols[target_symbol.index()].name
            )
        })?;

    let kind = match target_def.operation {
        TypeOperation::Struct => MetaTypeKind::Struct,
        TypeOperation::Newtype => MetaTypeKind::Newtype,
        TypeOperation::Enum => MetaTypeKind::Enum,
        other => {
            return Err(format!(
                "AutoImpl target `{}` has unsupported kind {other:?}",
                mir.symbols[target_symbol.index()].name
            ));
        }
    };

    let expr_positions: BTreeMap<(SymbolId, String), BTreeSet<usize>> = mir
        .auto_impl_attrs
        .iter()
        .map(|spec| {
            (
                (spec.trait_symbol, spec.attr_name.clone()),
                spec.expr_arg_positions.iter().copied().collect(),
            )
        })
        .collect();

    let mut type_attrs = Vec::new();
    let mut member_attrs: BTreeMap<String, Vec<MetaAttrInstance>> = BTreeMap::new();
    let trait_module = mir.symbols[trait_symbol.index()]
        .module
        .map(|m| mir.modules[m.index()].name.clone())
        .unwrap_or_default();
    for attr_use in attr_uses {
        let positions = expr_positions.get(&(trait_symbol, attr_use.attr_name.clone()));
        let mut args = Vec::with_capacity(attr_use.args.len());
        for (idx, &arg_node) in attr_use.args.iter().enumerate() {
            let is_expr_ref = positions.is_some_and(|set| set.contains(&idx));
            args.push(extract_attr_arg(mir, arg_node, is_expr_ref)?);
        }
        let attr_sym = match attr_use.attr_symbol {
            Some(sym) => meta_sym(mir, sym),
            None => MetaSym {
                module: trait_module.clone(),
                name: attr_use.attr_name.clone(),
            },
        };
        let instance = MetaAttrInstance {
            attr: attr_sym,
            args,
            loc: meta_loc(mir, attr_use.location),
        };
        match (attr_use.site, &attr_use.member_name) {
            (AutoImplSite::Type, _) => type_attrs.push(instance),
            (AutoImplSite::Field | AutoImplSite::Variant, Some(name)) => {
                member_attrs.entry(name.clone()).or_default().push(instance);
            }
            _ => {}
        }
    }

    let type_params: Vec<String> = target_def
        .parameters
        .iter()
        .map(|p| mir.symbols[p.index()].name.clone())
        .collect();

    let mut fields = Vec::new();
    let mut variants = Vec::new();
    for member in &target_def.members {
        let loc = meta_loc(mir, mir.hir[member.syntax.index()].location);
        let attrs = member_attrs.remove(&member.name).unwrap_or_default();
        match target_def.operation {
            TypeOperation::Struct | TypeOperation::Newtype => {
                let ty = member
                    .payload
                    .and_then(|slot| slot_to_type_ref(mir, slot))
                    .ok_or_else(|| format!("missing field type for `{}`", member.name))?;
                fields.push(MetaFieldDecl {
                    name: member.name.clone(),
                    ty,
                    attrs,
                    loc,
                });
            }
            TypeOperation::Enum => {
                let payload = match member.payload {
                    Some(slot) => Some(slot_to_type_ref(mir, slot).ok_or_else(|| {
                        format!("missing variant payload type for `{}`", member.name)
                    })?),
                    None => None,
                };
                variants.push(MetaVariantDecl {
                    name: member.name.clone(),
                    payload,
                    attrs,
                    loc,
                });
            }
            _ => {}
        }
    }

    let target_sym = meta_sym(mir, target_symbol);
    let mut trait_attrs = Vec::new();
    for sym in &mir.symbols {
        if let SymbolKind::Declaration(_) = sym.kind
            && let ResolveState::Bound(_) = sym.resolution
        {
            break;
        }
    }
    trait_attrs.clear();

    Ok(MetaAutoImplInput {
        target: MetaTypeDecl {
            sym: target_sym,
            kind,
            type_params,
            fields,
            variants,
            attrs: type_attrs,
            loc: meta_loc(mir, location),
        },
        trait_sym: meta_sym(mir, trait_symbol),
        trait_attrs,
    })
}
