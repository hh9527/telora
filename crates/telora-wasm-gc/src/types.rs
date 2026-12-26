//! Closed Telora TypeId -> WasmGC TypeSection mapping and Host Manifest.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{
    GenericInstanceId, HirId, Mir, SealedExecutable, TypeConstructor as T, TypeId, TypeOperation,
    TypeSlotId, TypeState,
};
use wasm_encoder::{
    AbstractHeapType, ArrayType, CompositeInnerType, CompositeType, FieldType, FuncType, HeapType,
    RefType, StorageType, StructType, SubType, TypeSection, ValType,
};

/// Fixed standalone `final` WasmGC types shared directly with Host `StructRefPre` / `ArrayRefPre`.
pub const TY_BYTES: u32 = 0; // (array (mut i8))
pub const TY_INT: u32 = 1; // (struct i64 i64)
pub const TY_FLOAT: u32 = 2; // (struct i64 f64)
pub const TY_BOOL: u32 = 3; // (struct i64 i32)
pub const TY_UNIT: u32 = 4; // (struct i64)
pub const TY_STR: u32 = 5; // (struct i64 (ref $Bytes) i32 i32)
pub const TY_BYTES_VAL: u32 = 6; // (struct i64 (ref $Bytes) i32 i32)
pub const TY_META: u32 = 7; // (struct i64 i32)
pub const TY_HANDLE: u32 = 8; // (struct i64 i32)
pub const TY_ANY_ARR: u32 = 9; // (array (mut (ref null any)))
pub const TY_TEST: u32 = 10; // (struct i64 i32 (ref null any) i32 (ref null any) i32)
pub const TY_JSON_BUF: u32 = 11; // (struct (mut (ref $Bytes)) (mut i32))
pub const TY_I32_ARR: u32 = 12; // (array (mut i32))
pub const TY_FMT: u32 = 13; // (rec (struct i64 i32 (ref null $Fmt) (ref null $Bytes) i32 i32 (ref null $Fmt) i32))
pub const FMT_KIND_EMPTY: i32 = 0;
pub const FMT_KIND_STR: i32 = 1;
pub const FMT_KIND_INT: i32 = 2;
pub const FMT_KIND_FLOAT: i32 = 3;
pub const FMT_KIND_JSON_FLOAT: i32 = 4;
pub const FMT_KIND_JSON_STR: i32 = 5;
pub const FMT_KIND_FMT: i32 = 6;
pub const FMT_KIND_CONCAT_HEAD: i32 = 7;
pub const FMT_KIND_CONCAT_ITEM: i32 = 8;
pub const FMT_KIND_CONCAT_STR: i32 = 9;
pub const TY_PAR_LEX: u32 = 14; // parser pull-lexer & growable buffer state struct
pub const REC_BASE: u32 = 15;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DataModuleInfo {
    pub symbol: u32,
    pub name: String,
    pub demand_slot: u32,
    pub ty: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GlobalInfo {
    pub symbol: u32,
    pub name: String,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub short_name: String,
    #[serde(default)]
    pub node: u32,
    #[serde(default)]
    pub loc: i64,
    pub demand_slot: u32,
    pub ty: u32,
}

mod compact_types {
    use super::{TypeInfo, TypeKind};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    fn placeholder() -> TypeInfo {
        TypeInfo {
            kind: TypeKind::CompileTime,
            wasm_type: None,
            backing_type: None,
            backing_val_type: None,
            fields: Vec::new(),
            variants: Vec::new(),
            elem: None,
            key: None,
            fn_params: Vec::new(),
            fn_ret: None,
        }
    }

    #[derive(Serialize)]
    struct SparseTypesRef<'a> {
        len: usize,
        items: Vec<(usize, &'a TypeInfo)>,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RawTypes {
        Array(Vec<TypeInfo>),
        Sparse {
            len: usize,
            items: Vec<(usize, TypeInfo)>,
        },
    }

    pub fn serialize<S: Serializer>(types: &[TypeInfo], ser: S) -> Result<S::Ok, S::Error> {
        let items: Vec<(usize, &TypeInfo)> = types
            .iter()
            .enumerate()
            .filter(|(_, info)| info.kind != TypeKind::CompileTime || info.wasm_type.is_some())
            .collect();
        SparseTypesRef {
            len: types.len(),
            items,
        }
        .serialize(ser)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<TypeInfo>, D::Error> {
        match RawTypes::deserialize(de)? {
            RawTypes::Array(vec) => Ok(vec),
            RawTypes::Sparse { len, items } => {
                let mut out = vec![placeholder(); len];
                for (idx, info) in items {
                    let slot = out
                        .get_mut(idx)
                        .ok_or_else(|| serde::de::Error::custom(format!("manifest type index {idx} out of bounds ({len})")))?;
                    *slot = info;
                }
                Ok(out)
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Manifest {
    pub root_type: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_type: Option<u32>,
    #[serde(with = "compact_types")]
    pub types: Vec<TypeInfo>,
    pub sources: Vec<SourceInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_modules: Vec<DataModuleInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub globals: Vec<GlobalInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arg_witness_types: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_handler_global: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceInfo {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub lines: Vec<[u32; 2]>,
    #[serde(default)]
    pub module: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeKind {
    Int,
    Float,
    Bool,
    Unit,
    String,
    Bytes,
    Meta,
    Handle,
    Test,
    Function,
    Never,
    Record,
    Tuple,
    Newtype,
    Enum,
    Option,
    Array,
    Dict,
    CompileTime,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FieldInfo {
    pub name: String,
    pub ty: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VariantInfo {
    pub name: String,
    pub payload: Option<u32>,
    pub wasm_type: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypeInfo {
    pub kind: TypeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_type: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_type: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_val_type: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<VariantInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elem: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fn_params: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fn_ret: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct TypeLayoutGc {
    pub wasm_type: Option<u32>,
    pub sig_type: Option<u32>,
    pub backing_arr: Option<u32>,
    pub backing_val_arr: Option<u32>,
    pub variant_types: Vec<u32>,
    pub variant_payloads: Vec<Option<TypeId>>,
    pub variant_names: Vec<String>,
    pub field_types: Vec<TypeId>,
    pub field_names: Vec<String>,
}

pub struct TypeRegistry {
    pub infos: Vec<TypeInfo>,
    pub layouts: Vec<TypeLayoutGc>,
    pub rec_types: Vec<SubType>,
    pub fn_types: Vec<(Vec<ValType>, Vec<ValType>)>,
    pub value_type: Option<u32>,
    pub value_type_id: Option<TypeId>,
    pub string_type: Option<TypeId>,
}

pub fn ref_concrete(nullable: bool, index: u32) -> ValType {
    ValType::Ref(RefType {
        nullable,
        heap_type: HeapType::Concrete(index),
    })
}

pub fn ref_abstract(nullable: bool, ty: AbstractHeapType) -> ValType {
    ValType::Ref(RefType {
        nullable,
        heap_type: HeapType::Abstract { shared: false, ty },
    })
}

fn f_const(val: ValType) -> FieldType {
    FieldType {
        element_type: StorageType::Val(val),
        mutable: false,
    }
}

fn f_mut(val: ValType) -> FieldType {
    FieldType {
        element_type: StorageType::Val(val),
        mutable: true,
    }
}

fn final_struct(fields: Vec<FieldType>) -> SubType {
    SubType {
        is_final: true,
        supertype_idx: None,
        composite_type: CompositeType {
            inner: CompositeInnerType::Struct(StructType {
                fields: fields.into_boxed_slice(),
            }),
            shared: false,
            descriptor: None,
            describes: None,
        },
    }
}

fn final_array(elem: FieldType) -> SubType {
    SubType {
        is_final: true,
        supertype_idx: None,
        composite_type: CompositeType {
            inner: CompositeInnerType::Array(ArrayType(elem)),
            shared: false,
            descriptor: None,
            describes: None,
        },
    }
}

pub fn builtin_variant(c: &T, index: u32) -> Option<(&'static str, Option<usize>)> {
    Some(match (c, index) {
        (T::Option, 0) => ("None", None),
        (T::Option, 1) => ("Some", Some(0)),
        (T::Result, 0) => ("Err", Some(1)),
        (T::Result, 1) => ("Ok", Some(0)),
        (T::FoldControl, 0) => ("Break", Some(1)),
        (T::FoldControl, 1) => ("Continue", Some(0)),
        _ => return None,
    })
}

fn is_std_value_type(mir: &Mir, ty: TypeId) -> bool {
    let T::Nominal(sym) = mir.types[ty.index()].constructor else {
        return false;
    };
    let s = &mir.symbols[sym.index()];
    s.name == "Value"
        && s.module
            .is_some_and(|m| mir.modules[m.index()].name.as_str() == "std/value")
}

fn find_value_type_id(mir: &Mir) -> Option<TypeId> {
    for slot in &mir.ty_slots {
        if let telora_core::mir::TypeState::Known(ty) = slot
            && is_std_value_type(mir, *ty)
        {
            return Some(*ty);
        }
    }
    for ty in &mir.types {
        for &arg in &ty.arguments {
            if is_std_value_type(mir, arg) {
                return Some(arg);
            }
        }
    }
    for inst in &mir.generic_instances {
        if is_std_value_type(mir, inst.signature) {
            return Some(inst.signature);
        }
        for &(_, ty) in &inst.types {
            if is_std_value_type(mir, ty) {
                return Some(ty);
            }
        }
    }
    for layout in mir.type_layouts.iter().flatten() {
        if is_std_value_type(mir, layout.body) {
            return Some(layout.body);
        }
        for &mt in layout.members.iter().flatten() {
            if is_std_value_type(mir, mt) {
                return Some(mt);
            }
        }
    }
    None
}

fn find_string_type_id(mir: &Mir) -> Option<TypeId> {
    for slot in &mir.ty_slots {
        if let telora_core::mir::TypeState::Known(ty) = slot
            && mir.types[ty.index()].constructor == T::String
        {
            return Some(*ty);
        }
    }
    for ty in &mir.types {
        for &arg in &ty.arguments {
            if mir.types[arg.index()].constructor == T::String {
                return Some(arg);
            }
        }
    }
    for inst in &mir.generic_instances {
        if mir.types[inst.signature.index()].constructor == T::String {
            return Some(inst.signature);
        }
        for &(_, ty) in &inst.types {
            if mir.types[ty.index()].constructor == T::String {
                return Some(ty);
            }
        }
    }
    None
}

fn slot_known_type(mir: &Mir, mut slot: TypeSlotId) -> Option<TypeId> {
    for _ in 0..mir.ty_slots.len() {
        match mir.ty_slots.get(slot.index())? {
            TypeState::Known(ty) => return Some(*ty),
            TypeState::ProxyTo(next) => slot = *next,
            _ => return None,
        }
    }
    None
}

fn mark_ty(reachable: &mut [bool], work: &mut Vec<TypeId>, ty: TypeId) {
    if let Some(slot) = reachable.get_mut(ty.index())
        && !*slot
    {
        *slot = true;
        work.push(ty);
    }
}

fn seed_node_type(
    mir: &Mir,
    node: HirId,
    instance: Option<GenericInstanceId>,
    reachable: &mut [bool],
    work: &mut Vec<TypeId>,
) {
    if let Some(inst_id) = instance {
        let inst = &mir.generic_instances[inst_id.index()];
        if let Some(ty) = inst.ty(node) {
            mark_ty(reachable, work, ty);
        }
        if let Some(adj) = inst.adjustment(node) {
            mark_ty(reachable, work, adj);
        }
    } else {
        if let Some(ty) = slot_known_type(mir, node.ty()) {
            mark_ty(reachable, work, ty);
        }
        if let Some(adj_slot) = mir.value_adjustments[node.index()]
            && let Some(adj) = slot_known_type(mir, adj_slot)
        {
            mark_ty(reachable, work, adj);
        }
    }
}

fn collect_reachable_types(executable: &SealedExecutable<'_>) -> Vec<bool> {
    let mir = executable.sealed_mir().mir();
    let mut reachable = vec![false; mir.types.len()];
    let mut work = Vec::new();
    let mut seen_instances = BTreeSet::new();

    if let Some(str_ty) = find_string_type_id(mir) {
        mark_ty(&mut reachable, &mut work, str_ty);
    }
    let root_is_fn1 = matches!(
        mir.ty_slots[executable.root().index()],
        TypeState::Known(ty)
            if mir.types[ty.index()].constructor == T::Function
                && mir.types[ty.index()].arguments.len() == 2
    );
    if (!mir.abi_imports.is_empty() || !mir.abi_exports.is_empty() || root_is_fn1)
        && let Some(vty) = find_value_type_id(mir)
    {
        mark_ty(&mut reachable, &mut work, vty);
    }

    seed_node_type(mir, executable.root(), None, &mut reachable, &mut work);

    for &sym in executable.globals() {
        if mir.symbol_generics[sym.index()].is_empty()
            && let Some(ty) = slot_known_type(mir, mir.symbol_types[sym.index()])
        {
            mark_ty(&mut reachable, &mut work, ty);
        }
    }

    let mut seed_instance = |inst_id: GenericInstanceId, reachable: &mut [bool], work: &mut Vec<TypeId>| {
        if !seen_instances.insert(inst_id) {
            return;
        }
        let inst = &mir.generic_instances[inst_id.index()];
        mark_ty(reachable, work, inst.signature);
        for &(_, ty) in &inst.types {
            mark_ty(reachable, work, ty);
        }
        for &(_, ty) in &inst.adjustments {
            mark_ty(reachable, work, ty);
        }
    };

    for &inst_id in executable.instances() {
        seed_instance(inst_id, &mut reachable, &mut work);
    }

    for r in executable.closure().nodes() {
        seed_node_type(mir, r.node, r.instance, &mut reachable, &mut work);
        if let Some(sym) = mir.hir_symbols[r.node.index()]
            && mir.symbol_generics[sym.index()].is_empty()
            && let Some(ty) = slot_known_type(mir, mir.symbol_types[sym.index()])
        {
            mark_ty(&mut reachable, &mut work, ty);
        }
        if let Some(record) = mir.staged_calls.get(&r.node) {
            mark_ty(&mut reachable, &mut work, record.value_type);
            mark_ty(&mut reachable, &mut work, record.result_type);
            for &arg_ty in &record.arg_types {
                mark_ty(&mut reachable, &mut work, arg_ty);
            }
        }
        if let Some(inst_id) = r.instance {
            seed_instance(inst_id, &mut reachable, &mut work);
        }
    }

    for &index in executable.regex_parsers() {
        let parser = &mir.regex_parsers[index];
        mark_ty(&mut reachable, &mut work, parser.owner);
        seed_node_type(mir, parser.regex_expr, parser.instance, &mut reachable, &mut work);
    }

    for &index in executable.checks() {
        let check = &mir.construction_checks[index];
        mark_ty(&mut reachable, &mut work, check.signature);
        seed_node_type(mir, check.checker, check.instance, &mut reachable, &mut work);
    }

    while let Some(ty) = work.pop() {
        for &arg in &mir.types[ty.index()].arguments {
            mark_ty(&mut reachable, &mut work, arg);
        }
        if let Some(nlay) = &mir.type_layouts[ty.index()] {
            for &mt in nlay.members.iter().flatten() {
                mark_ty(&mut reachable, &mut work, mt);
            }
        }
    }

    reachable
}

impl TypeRegistry {
    pub fn build(mir: &Mir) -> Result<Self, String> {
        Self::build_with_reachable(mir, None)
    }

    pub fn build_for_executable(executable: &SealedExecutable<'_>) -> Result<Self, String> {
        let mir = executable.sealed_mir().mir();
        let reachable = collect_reachable_types(executable);
        Self::build_with_reachable(mir, Some(&reachable))
    }

    fn build_with_reachable(mir: &Mir, reachable: Option<&[bool]>) -> Result<Self, String> {
        let n = mir.types.len();
        let is_reachable = |idx: usize| reachable.is_none_or(|mask| mask.get(idx).copied().unwrap_or(false));
        let value_type_id = find_value_type_id(mir).filter(|v| is_reachable(v.index()));
        let value_type = value_type_id.map(|v| v.index() as u32);
        let mut reg = Self {
            infos: Vec::with_capacity(n),
            layouts: vec![
                TypeLayoutGc {
                    wasm_type: None,
                    sig_type: None,
                    backing_arr: None,
                    backing_val_arr: None,
                    variant_types: Vec::new(),
                    variant_payloads: Vec::new(),
                    variant_names: Vec::new(),
                    field_types: Vec::new(),
                    field_names: Vec::new(),
                };
                n
            ],
            rec_types: Vec::new(),
            fn_types: Vec::new(),
            value_type,
            value_type_id,
            string_type: find_string_type_id(mir),
        };

        let def_by_sym: BTreeMap<_, _> = mir
            .type_definitions
            .iter()
            .enumerate()
            .map(|(idx, d)| (d.symbol, idx))
            .collect();

        // Pass 1: assign fixed types, fields, variants, and rec-group Wasm type indices.
        for (i, ty) in mir.types.iter().enumerate() {
            let mut info = TypeInfo {
                kind: TypeKind::CompileTime,
                wasm_type: None,
                backing_type: None,
                backing_val_type: None,
                fields: Vec::new(),
                variants: Vec::new(),
                elem: None,
                key: None,
                fn_params: Vec::new(),
                fn_ret: None,
            };
            if !is_reachable(i) {
                reg.infos.push(info);
                continue;
            }
            let lay = &mut reg.layouts[i];
            match &ty.constructor {
                T::Int => {
                    info.kind = TypeKind::Int;
                    info.wasm_type = Some(TY_INT);
                    lay.wasm_type = Some(TY_INT);
                }
                T::Float => {
                    info.kind = TypeKind::Float;
                    info.wasm_type = Some(TY_FLOAT);
                    lay.wasm_type = Some(TY_FLOAT);
                }
                T::Bool => {
                    info.kind = TypeKind::Bool;
                    info.wasm_type = Some(TY_BOOL);
                    lay.wasm_type = Some(TY_BOOL);
                }
                T::String => {
                    info.kind = TypeKind::String;
                    info.wasm_type = Some(TY_STR);
                    lay.wasm_type = Some(TY_STR);
                }
                T::Bytes => {
                    info.kind = TypeKind::Bytes;
                    info.wasm_type = Some(TY_BYTES_VAL);
                    lay.wasm_type = Some(TY_BYTES_VAL);
                }
                T::Type | T::TypeOf => {
                    info.kind = TypeKind::Meta;
                    info.wasm_type = Some(TY_META);
                    lay.wasm_type = Some(TY_META);
                }
                T::Native(id) if (id.module, id.slot) == (33, 0) => {
                    info.kind = TypeKind::Test;
                    info.wasm_type = Some(TY_TEST);
                    lay.wasm_type = Some(TY_TEST);
                }
                T::Native(id) if (id.module, id.slot) == (20, 1) => {
                    info.kind = TypeKind::Handle;
                    info.wasm_type = Some(TY_FMT);
                    lay.wasm_type = Some(TY_FMT);
                }
                T::Native(_) => {
                    info.kind = TypeKind::Handle;
                    info.wasm_type = Some(TY_HANDLE);
                    lay.wasm_type = Some(TY_HANDLE);
                }
                T::Never => {
                    info.kind = TypeKind::Never;
                }
                T::Tuple if ty.arguments.is_empty() => {
                    info.kind = TypeKind::Unit;
                    info.wasm_type = Some(TY_UNIT);
                    lay.wasm_type = Some(TY_UNIT);
                }
                T::Tuple => {
                    info.kind = TypeKind::Tuple;
                    let idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![])); // placeholder
                    lay.wasm_type = Some(idx);
                    info.wasm_type = Some(idx);
                    for (k, &arg) in ty.arguments.iter().enumerate() {
                        lay.field_names.push(k.to_string());
                        lay.field_types.push(arg);
                        info.fields.push(FieldInfo {
                            name: k.to_string(),
                            ty: arg.index() as u32,
                        });
                    }
                }
                T::Newtype => {
                    info.kind = TypeKind::Newtype;
                    let idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    lay.wasm_type = Some(idx);
                    info.wasm_type = Some(idx);
                    let arg = ty.arguments[0];
                    lay.field_names.push("0".into());
                    lay.field_types.push(arg);
                    info.fields.push(FieldInfo {
                        name: "0".into(),
                        ty: arg.index() as u32,
                    });
                }
                T::Record(names) => {
                    info.kind = TypeKind::Record;
                    let idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    lay.wasm_type = Some(idx);
                    info.wasm_type = Some(idx);
                    for (name, &arg) in names.iter().zip(&ty.arguments) {
                        lay.field_names.push(name.clone());
                        lay.field_types.push(arg);
                        info.fields.push(FieldInfo {
                            name: name.clone(),
                            ty: arg.index() as u32,
                        });
                    }
                }
                T::Enum(variants) => {
                    info.kind = TypeKind::Enum;
                    let base_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    lay.wasm_type = Some(base_idx);
                    info.wasm_type = Some(base_idx);
                    let mut args = ty.arguments.iter().copied();
                    for (name, has_payload) in variants {
                        let p = if *has_payload {
                            Some(args.next().ok_or("WasmGC: enum variant missing payload")?)
                        } else {
                            None
                        };
                        let v_idx = REC_BASE + reg.rec_types.len() as u32;
                        reg.rec_types.push(final_struct(vec![]));
                        lay.variant_names.push(name.clone());
                        lay.variant_payloads.push(p);
                        lay.variant_types.push(v_idx);
                        info.variants.push(VariantInfo {
                            name: name.clone(),
                            payload: p.map(|t| t.index() as u32),
                            wasm_type: v_idx,
                        });
                    }
                }
                T::Option | T::Result | T::FoldControl => {
                    info.kind = if ty.constructor == T::Option {
                        TypeKind::Option
                    } else {
                        TypeKind::Enum
                    };
                    let base_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    lay.wasm_type = Some(base_idx);
                    info.wasm_type = Some(base_idx);
                    let mut v = 0;
                    while let Some((name, arg_i)) = builtin_variant(&ty.constructor, v) {
                        let p = arg_i.map(|a| ty.arguments[a]);
                        let v_idx = REC_BASE + reg.rec_types.len() as u32;
                        reg.rec_types.push(final_struct(vec![]));
                        lay.variant_names.push(name.into());
                        lay.variant_payloads.push(p);
                        lay.variant_types.push(v_idx);
                        info.variants.push(VariantInfo {
                            name: name.into(),
                            payload: p.map(|t| t.index() as u32),
                            wasm_type: v_idx,
                        });
                        v += 1;
                    }
                }
                T::Nominal(sym) => {
                    if let (Some(&def_idx), Some(nlay)) =
                        (def_by_sym.get(sym), &mir.type_layouts[i])
                    {
                        let def = &mir.type_definitions[def_idx];
                        match def.operation {
                            TypeOperation::Struct | TypeOperation::Newtype => {
                                info.kind = if def.operation == TypeOperation::Newtype {
                                    TypeKind::Newtype
                                } else {
                                    TypeKind::Record
                                };
                                let idx = REC_BASE + reg.rec_types.len() as u32;
                                reg.rec_types.push(final_struct(vec![]));
                                lay.wasm_type = Some(idx);
                                info.wasm_type = Some(idx);
                                for (m, &mt) in def.members.iter().zip(&nlay.members) {
                                    let fty = mt.ok_or("WasmGC: missing nominal field type")?;
                                    lay.field_names.push(m.name.clone());
                                    lay.field_types.push(fty);
                                    info.fields.push(FieldInfo {
                                        name: m.name.clone(),
                                        ty: fty.index() as u32,
                                    });
                                }
                            }
                            TypeOperation::Enum => {
                                info.kind = TypeKind::Enum;
                                let base_idx = REC_BASE + reg.rec_types.len() as u32;
                                reg.rec_types.push(final_struct(vec![]));
                                lay.wasm_type = Some(base_idx);
                                info.wasm_type = Some(base_idx);
                                for (m, &mt) in def.members.iter().zip(&nlay.members) {
                                    let v_idx = REC_BASE + reg.rec_types.len() as u32;
                                    reg.rec_types.push(final_struct(vec![]));
                                    lay.variant_names.push(m.name.clone());
                                    lay.variant_payloads.push(mt);
                                    lay.variant_types.push(v_idx);
                                    info.variants.push(VariantInfo {
                                        name: m.name.clone(),
                                        payload: mt.map(|t| t.index() as u32),
                                        wasm_type: v_idx,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                T::Array => {
                    info.kind = TypeKind::Array;
                    let elem = ty.arguments[0];
                    let arr_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    let view_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    lay.backing_arr = Some(arr_idx);
                    lay.wasm_type = Some(view_idx);
                    info.backing_type = Some(arr_idx);
                    info.wasm_type = Some(view_idx);
                    info.elem = Some(elem.index() as u32);
                }
                T::Dict => {
                    info.kind = TypeKind::Dict;
                    let val_ty = ty.arguments[0];
                    let key_ty = ty.arguments[1];
                    let k_arr_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    let v_arr_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    let dict_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    lay.backing_arr = Some(k_arr_idx);
                    lay.backing_val_arr = Some(v_arr_idx);
                    lay.wasm_type = Some(dict_idx);
                    info.backing_type = Some(k_arr_idx);
                    info.backing_val_type = Some(v_arr_idx);
                    info.wasm_type = Some(dict_idx);
                    info.elem = Some(val_ty.index() as u32);
                    info.key = Some(key_ty.index() as u32);
                }
                T::Function => {
                    info.kind = TypeKind::Function;
                    if let Some((&ret, args)) = ty.arguments.split_last() {
                        info.fn_params = args.iter().map(|a| a.index() as u32).collect();
                        info.fn_ret = Some(ret.index() as u32);
                    }
                    let sig_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    let clo_idx = REC_BASE + reg.rec_types.len() as u32;
                    reg.rec_types.push(final_struct(vec![]));
                    lay.sig_type = Some(sig_idx);
                    lay.wasm_type = Some(clo_idx);
                    info.wasm_type = Some(clo_idx);
                }
                T::Unchecked | T::Meta | T::Namespace(_) | T::Parameter(_) | T::Bound(_)
                | T::Quantified(_) | T::TypeFunction(_) | T::StagedTypeFn(_) | T::StagedFn(_)
                | T::TypeIndex(_) | T::TypeList | T::ArrayLiteral
                | T::TupleLiteral => {}
            }
            reg.infos.push(info);
        }

        // Resolve Unchecked(Owner) aliases now that all owner types are assigned.
        for (i, ty) in mir.types.iter().enumerate() {
            if !is_reachable(i) {
                continue;
            }
            if ty.constructor == T::Unchecked
                && let Some(&owner) = ty.arguments.first()
            {
                reg.infos[i] = reg.infos[owner.index()].clone();
                reg.layouts[i] = reg.layouts[owner.index()].clone();
            }
        }

        // Pass 2: materialize concrete SubType definitions inside rec_types.
        for i in 0..n {
            if !is_reachable(i) {
                continue;
            }
            let ty = &mir.types[i];
            if ty.constructor == T::Unchecked {
                continue;
            }
            let lay = reg.layouts[i].clone();
            match &ty.constructor {
                T::Tuple | T::Newtype | T::Record(_) | T::Nominal(_)
                    if !lay.field_types.is_empty()
                        || (matches!(reg.infos[i].kind, TypeKind::Record | TypeKind::Tuple)
                            && lay.variant_types.is_empty()
                            && lay.wasm_type.is_some()) =>
                {
                    if let Some(w_idx) = lay.wasm_type
                        && w_idx >= REC_BASE
                    {
                        let mut fields = vec![f_const(ValType::I64)];
                        for &ft in &lay.field_types {
                            fields.push(f_mut(reg.valtype(ft, false)));
                        }
                        reg.rec_types[(w_idx - REC_BASE) as usize] = final_struct(fields);
                    }
                }
                T::Enum(_) | T::Option | T::Result | T::FoldControl | T::Nominal(_)
                    if !lay.variant_types.is_empty() =>
                {
                    let base_idx = lay.wasm_type.unwrap();
                    reg.rec_types[(base_idx - REC_BASE) as usize] = SubType {
                        is_final: false,
                        supertype_idx: None,
                        composite_type: CompositeType {
                            inner: CompositeInnerType::Struct(StructType {
                                fields: vec![f_const(ValType::I64), f_const(ValType::I32)]
                                    .into_boxed_slice(),
                            }),
                            shared: false,
                            descriptor: None,
                            describes: None,
                        },
                    };
                    for (&v_idx, &p_opt) in
                        lay.variant_types.iter().zip(&lay.variant_payloads)
                    {
                        let mut fields = vec![f_const(ValType::I64), f_const(ValType::I32)];
                        if let Some(pt) = p_opt {
                            fields.push(f_const(reg.valtype(pt, false)));
                        }
                        reg.rec_types[(v_idx - REC_BASE) as usize] = SubType {
                            is_final: true,
                            supertype_idx: Some(base_idx),
                            composite_type: CompositeType {
                                inner: CompositeInnerType::Struct(StructType {
                                    fields: fields.into_boxed_slice(),
                                }),
                                shared: false,
                                descriptor: None,
                                describes: None,
                            },
                        };
                    }
                }
                T::Array => {
                    let elem = ty.arguments[0];
                    let arr_idx = lay.backing_arr.unwrap();
                    let view_idx = lay.wasm_type.unwrap();
                    reg.rec_types[(arr_idx - REC_BASE) as usize] =
                        final_array(f_mut(reg.valtype(elem, true)));
                    reg.rec_types[(view_idx - REC_BASE) as usize] = final_struct(vec![
                        f_const(ValType::I64),
                        f_const(ref_concrete(false, arr_idx)),
                        f_const(ValType::I32),
                        f_const(ValType::I32),
                        f_mut(ValType::I32),
                    ]);
                }
                T::Dict => {
                    let val_ty = ty.arguments[0];
                    let key_ty = ty.arguments[1];
                    let k_arr_idx = lay.backing_arr.unwrap();
                    let v_arr_idx = lay.backing_val_arr.unwrap();
                    let dict_idx = lay.wasm_type.unwrap();
                    reg.rec_types[(k_arr_idx - REC_BASE) as usize] =
                        final_array(f_mut(reg.valtype(key_ty, true)));
                    reg.rec_types[(v_arr_idx - REC_BASE) as usize] =
                        final_array(f_mut(reg.valtype(val_ty, true)));
                    reg.rec_types[(dict_idx - REC_BASE) as usize] = final_struct(vec![
                        f_const(ValType::I64),
                        f_const(ref_concrete(false, k_arr_idx)),
                        f_const(ref_concrete(false, v_arr_idx)),
                        f_const(ValType::I32),
                    ]);
                }
                T::Function => {
                    let sig_idx = lay.sig_type.unwrap();
                    let clo_idx = lay.wasm_type.unwrap();
                    let (&ret, args) = ty.arguments.split_last().ok_or("WasmGC: fn missing ret")?;
                    let mut params = Vec::with_capacity(args.len() + 2);
                    params.push(ref_abstract(true, AbstractHeapType::Any));
                    for &arg in args {
                        params.push(reg.valtype(arg, false));
                    }
                    params.push(ValType::I64); // call_loc
                    let res = reg.valtype(ret, true);
                    reg.rec_types[(sig_idx - REC_BASE) as usize] = SubType {
                        is_final: true,
                        supertype_idx: None,
                        composite_type: CompositeType {
                            inner: CompositeInnerType::Func(FuncType::new(params, [res])),
                            shared: false,
                            descriptor: None,
                            describes: None,
                        },
                    };
                    reg.rec_types[(clo_idx - REC_BASE) as usize] = final_struct(vec![
                        f_const(ValType::I64),
                        f_mut(ref_concrete(true, sig_idx)),
                        f_mut(ref_abstract(true, AbstractHeapType::Any)),
                    ]);
                }
                _ => {}
            }
        }

        Ok(reg)
    }

    pub fn alloc_env_struct(&mut self, fields: &[TypeId]) -> u32 {
        assert!(
            self.fn_types.is_empty(),
            "alloc_env_struct must run before alloc_fn_type"
        );
        let idx = REC_BASE + self.rec_types.len() as u32;
        let defs = fields
            .iter()
            .map(|&t| f_const(self.valtype(t, false)))
            .collect();
        self.rec_types.push(final_struct(defs));
        idx
    }

    pub fn alloc_fn_type(&mut self, params: Vec<ValType>, results: Vec<ValType>) -> u32 {
        if let Some(pos) = self
            .fn_types
            .iter()
            .position(|(p, r)| p == &params && r == &results)
        {
            return REC_BASE + self.rec_types.len() as u32 + pos as u32;
        }
        let idx = REC_BASE + self.rec_types.len() as u32 + self.fn_types.len() as u32;
        self.fn_types.push((params, results));
        idx
    }

    pub fn valtype(&self, ty: TypeId, nullable: bool) -> ValType {
        match self.layouts[ty.index()].wasm_type {
            Some(idx) => ref_concrete(nullable, idx),
            None => ref_abstract(true, AbstractHeapType::Any),
        }
    }

    pub fn wasm_type(&self, ty: TypeId) -> Option<u32> {
        self.layouts[ty.index()].wasm_type
    }

    pub fn encode_type_section(&self) -> TypeSection {
        let mut types = TypeSection::new();
        // 0: $Bytes = (array (mut i8))
        types.ty().array(&StorageType::I8, true);
        // 1: $Int = (struct i64 i64)
        types
            .ty()
            .struct_([f_const(ValType::I64), f_const(ValType::I64)]);
        // 2: $Float = (struct i64 f64)
        types
            .ty()
            .struct_([f_const(ValType::I64), f_const(ValType::F64)]);
        // 3: $Bool = (struct i64 i32)
        types
            .ty()
            .struct_([f_const(ValType::I64), f_const(ValType::I32)]);
        // 4: $Unit = (struct i64)
        types.ty().struct_([f_const(ValType::I64)]);
        // 5: $Str = (struct i64 (ref $Bytes) i32 i32)
        types.ty().struct_([
            f_const(ValType::I64),
            f_const(ref_concrete(false, TY_BYTES)),
            f_const(ValType::I32),
            f_const(ValType::I32),
        ]);
        // 6: $BytesVal = (struct i64 (ref $Bytes) i32 i32)
        types.ty().struct_([
            f_const(ValType::I64),
            f_const(ref_concrete(false, TY_BYTES)),
            f_const(ValType::I32),
            f_const(ValType::I32),
        ]);
        // 7: $Meta = (struct i64 i32)
        types
            .ty()
            .struct_([f_const(ValType::I64), f_const(ValType::I32)]);
        // 8: $Handle = (struct i64 i32)
        types
            .ty()
            .struct_([f_const(ValType::I64), f_const(ValType::I32)]);
        // 9: $AnyArr = (array (mut (ref null any)))
        types
            .ty()
            .array(&StorageType::Val(ref_abstract(true, AbstractHeapType::Any)), true);
        // 10: $Test = (struct i64 i32 (ref null any) i32 (ref null any) i32)
        types.ty().struct_([
            f_const(ValType::I64),
            f_const(ValType::I32),
            f_const(ref_abstract(true, AbstractHeapType::Any)),
            f_const(ValType::I32),
            f_const(ref_abstract(true, AbstractHeapType::Any)),
            f_const(ValType::I32),
        ]);
        // 11: $JsonBuf = (struct (mut (ref $Bytes)) (mut i32))
        types.ty().struct_([
            f_mut(ref_concrete(false, TY_BYTES)),
            f_mut(ValType::I32),
        ]);
        // 12: $I32Arr = (array (mut i32))
        types.ty().array(&StorageType::Val(ValType::I32), true);
        // 13: $Fmt = (rec (struct i64 i32 (ref null $Fmt) (ref null $Bytes) i32 i32 (ref null $Fmt) i32))
        types.ty().rec([final_struct(vec![
            f_const(ValType::I64),
            f_const(ValType::I32),
            f_const(ref_concrete(true, TY_FMT)),
            f_const(ref_concrete(true, TY_BYTES)),
            f_const(ValType::I32),
            f_const(ValType::I32),
            f_const(ref_concrete(true, TY_FMT)),
            f_const(ValType::I32),
        ])]);
        // 14: $ParLex = pull-lexer & token/snap/dyn buffer state (32 fields, indices 0..=31)
        types.ty().struct_([
            f_const(ref_concrete(false, TY_BYTES)), // 0: t_buf
            f_const(ValType::I32),                  // 1: t_off
            f_const(ValType::I32),                  // 2: l_mode_count
            f_const(ValType::I32),                  // 3: l_num_classes
            f_const(ValType::I32),                  // 4: l_off_mode_starts
            f_const(ValType::I32),                  // 5: l_off_trans
            f_const(ValType::I32),                  // 6: l_off_accept
            f_const(ValType::I32),                  // 7: l_off_rule_actions
            f_const(ref_concrete(false, TY_BYTES)), // 8: s_buf
            f_const(ValType::I32),                  // 9: s_off
            f_const(ValType::I32),                  // 10: s_len
            f_const(ValType::I32),                  // 11: err_kind
            f_const(ref_concrete(false, TY_BYTES)), // 12: lex_stack
            f_const(ref_concrete(false, TY_BYTES)), // 13: p_buf
            f_const(ValType::I32),                  // 14: p_tok_count
            f_const(ValType::I32),                  // 15: p_trivia_base
            f_mut(ValType::I32),                    // 16: byte_pos
            f_mut(ValType::I32),                    // 17: cur_mode
            f_mut(ValType::I32),                    // 18: cur_param
            f_mut(ValType::I32),                    // 19: span_start
            f_mut(ValType::I32),                    // 20: lex_sp
            f_mut(ref_concrete(false, TY_I32_ARR)), // 21: tok_buf
            f_mut(ValType::I32),                    // 22: tok_cap
            f_mut(ValType::I32),                    // 23: tok_cnt
            f_mut(ref_concrete(false, TY_I32_ARR)), // 24: snap_buf
            f_mut(ValType::I32),                    // 25: snap_cap
            f_mut(ref_concrete(false, TY_I32_ARR)), // 26: dyn_buf (stride 2: start, end)
            f_mut(ValType::I32),                    // 27: dyn_cap
            f_mut(ValType::I32),                    // 28: dyn_cnt
            f_mut(ValType::I32),                    // 29: peek_nt_idx
            f_const(ValType::I32),                  // 30: l_row_dedup
            f_const(ValType::I32),                  // 31: l_off_rows
        ]);

        if !self.rec_types.is_empty() {
            types.ty().rec(self.rec_types.iter().cloned());
        }
        for (params, results) in &self.fn_types {
            types
                .ty()
                .function(params.iter().copied(), results.iter().copied());
        }
        types
    }

    pub fn build_manifest(&self, mir: &Mir, root_type: TypeId) -> Manifest {
        let sources = mir
            .sources
            .files()
            .map(|f| {
                let lines: Vec<[u32; 2]> = f.line_index().ranges().collect();
                let module = mir.modules.iter().find_map(|m| match m.state {
                    telora_core::mir::ModuleState::Source { source, .. } if source == f.id() => {
                        Some(m.name.clone())
                    }
                    _ => None,
                });
                SourceInfo {
                    id: f.id().get(),
                    name: f.name.to_string(),
                    lines,
                    module,
                }
            })
            .collect();
        Manifest {
            root_type: root_type.index() as u32,
            value_type: self.value_type,
            types: self.infos.clone(),
            sources,
            data_modules: Vec::new(),
            globals: Vec::new(),
            arg_witness_types: Vec::new(),
            service_handler_global: None,
        }
    }
}
