use super::{HirId, ModuleId, SymbolId, TypeId};
use crate::source::Location;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeFnId(pub u32);

impl TypeFnId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeIndexId(pub u32);

impl TypeIndexId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage0Target {
    ExternalPlugin(String),
    Local(SymbolId),
    SdkEntry(String),
}

#[derive(Clone, Debug)]
pub struct TypeFnSpec {
    pub symbol: SymbolId,
    pub declaring_module: ModuleId,
    pub stage0_target: Stage0Target,
    pub param_count: usize,
    pub vocab: BTreeMap<String, SymbolId>,
    pub rhs_node: Option<HirId>,
    pub marker_node: HirId,
    pub location: Location,
}

#[derive(Clone, Debug)]
pub struct CanonicalTypeIndex {
    pub canonical_json: String,
    pub sha256: String,
    pub value: serde_json::Value,
}

pub fn canonicalize_json(value: &serde_json::Value) -> Result<(String, String), String> {
    fn write_canonical(value: &serde_json::Value, out: &mut String) -> Result<(), String> {
        match value {
            serde_json::Value::Null => out.push_str("null"),
            serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    out.push_str(&i.to_string());
                } else if let Some(u) = n.as_u64() {
                    out.push_str(&u.to_string());
                } else if let Some(f) = n.as_f64() {
                    if !f.is_finite() {
                        return Err("non-finite Float is not allowed in TypeIndex".into());
                    }
                    let normalized = if f == 0.0 { 0.0 } else { f };
                    let rendered = serde_json::to_string(&normalized)
                        .map_err(|e| format!("failed to canonicalize number: {e}"))?;
                    out.push_str(&rendered);
                } else {
                    return Err("unsupported JSON number in TypeIndex".into());
                }
            }
            serde_json::Value::String(s) => {
                let encoded = serde_json::to_string(s)
                    .map_err(|e| format!("failed to canonicalize string: {e}"))?;
                out.push_str(&encoded);
            }
            serde_json::Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_canonical(item, out)?;
                }
                out.push(']');
            }
            serde_json::Value::Object(map) => {
                let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
                entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
                out.push('{');
                for (i, (k, v)) in entries.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    let encoded = serde_json::to_string(k)
                        .map_err(|e| format!("failed to canonicalize object key: {e}"))?;
                    out.push_str(&encoded);
                    out.push(':');
                    write_canonical(v, out)?;
                }
                out.push('}');
            }
        }
        Ok(())
    }

    let mut canonical = String::new();
    write_canonical(value, &mut canonical)?;
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((canonical, digest))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaTypeLoc {
    pub source: String,
    pub start: i64,
    pub end: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaTypeSym {
    pub module: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetaTypeKind {
    Struct,
    Newtype,
    Enum,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MetaTypeIndex {
    Unindexed,
    Data(serde_json::Value),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaNamedTypeRef {
    pub name: String,
    pub type_args: Vec<MetaTypeData>,
    pub index: MetaTypeIndex,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaOpaqueTypeRef {
    pub id: i64,
    pub display_name: String,
    pub type_args: Vec<MetaTypeData>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MetaTypeData {
    Int,
    Float,
    String,
    Bool,
    Bytes,
    Unit,
    Never,
    Value,
    Tuple(Vec<MetaTypeData>),
    Array(Box<MetaTypeData>),
    Option(Box<MetaTypeData>),
    Result((Box<MetaTypeData>, Box<MetaTypeData>)),
    Dict(Box<MetaTypeData>),
    Record(Vec<(String, MetaTypeData)>),
    Fn((Vec<MetaTypeData>, Box<MetaTypeData>)),
    Named(MetaNamedTypeRef),
    Opaque(MetaOpaqueTypeRef),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MetaTypeAttrArg {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    Ident(String),
    Path(Vec<String>),
    ExprRef(String),
    List(Vec<MetaTypeAttrArg>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaTypeAttrInstance {
    pub attr: MetaTypeSym,
    pub args: Vec<MetaTypeAttrArg>,
    pub loc: MetaTypeLoc,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaOpaqueFieldDecl {
    pub name: String,
    pub ty: MetaTypeData,
    pub attrs: Vec<MetaTypeAttrInstance>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaOpaqueVariantDecl {
    pub name: String,
    pub payload: Option<MetaTypeData>,
    pub attrs: Vec<MetaTypeAttrInstance>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaOpaqueTypeDecl {
    pub id: i64,
    pub name: String,
    pub kind: MetaTypeKind,
    pub fields: Vec<MetaOpaqueFieldDecl>,
    pub variants: Vec<MetaOpaqueVariantDecl>,
    pub attrs: Vec<MetaTypeAttrInstance>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MetaTypeEvalArg {
    Type(MetaTypeData),
    Value(serde_json::Value),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaTypeEvalInput {
    pub args: Vec<MetaTypeEvalArg>,
    pub arg_locs: Vec<MetaTypeLoc>,
    pub decls: BTreeMap<String, MetaOpaqueTypeDecl>,
    pub call_loc: MetaTypeLoc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaTypeDiagnostic {
    pub message: String,
    pub loc: Option<MetaTypeLoc>,
}

#[derive(Clone, Debug)]
pub struct TypeFnEvalRequest {
    pub declaring_crate: String,
    pub plugin_entry: String,
    pub input: MetaTypeEvalInput,
    pub cache_key: String,
}

pub trait TypeFnEvaluator {
    fn eval_type_fn(&mut self, request: &TypeFnEvalRequest)
    -> Result<MetaTypeData, MetaTypeDiagnostic>;

    fn eval_staged_fn(
        &mut self,
        request: &StagedFnEvalRequest,
    ) -> Result<MetaStagedCallOutput, MetaTypeDiagnostic> {
        Err(MetaTypeDiagnostic {
            message: format!(
                "no staged_fn evaluator configured for `{}`",
                request.plugin_entry
            ),
            loc: Some(request.input.call_loc.clone()),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StagedFnId(pub u32);

impl StagedFnId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagedRuntimeTarget {
    Local(SymbolId),
    External(String),
}

#[derive(Clone, Debug)]
pub struct StagedFnSpec {
    pub symbol: SymbolId,
    pub declaring_module: ModuleId,
    pub stage0_target: Stage0Target,
    pub runtime_target: StagedRuntimeTarget,
    pub vocab: BTreeMap<String, SymbolId>,
    pub rhs_node: Option<HirId>,
    pub marker_node: HirId,
    pub location: Location,
}

#[derive(Clone, Debug)]
pub struct StagedCallRecord {
    pub staged_fn: StagedFnId,
    pub runtime_target: StagedRuntimeTarget,
    pub plan: serde_json::Value,
    pub arg_types: Vec<TypeId>,
    pub arg_is_type: Vec<bool>,
    pub value_type: TypeId,
    pub result_type: TypeId,
    pub location: Location,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaStagedCallArg {
    pub ty: MetaTypeData,
    pub is_type: bool,
    pub const_val: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaStagedCallInput {
    pub args: Vec<MetaStagedCallArg>,
    pub arg_locs: Vec<MetaTypeLoc>,
    pub decls: BTreeMap<String, MetaOpaqueTypeDecl>,
    pub call_loc: MetaTypeLoc,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaStagedCallOutput {
    pub result_type: MetaTypeData,
    pub plan: serde_json::Value,
}

#[derive(Clone, Debug)]
pub struct StagedFnEvalRequest {
    pub declaring_crate: String,
    pub plugin_entry: String,
    pub input: MetaStagedCallInput,
    pub cache_key: String,
}
