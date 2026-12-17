//! Pure WasmGC module assembler (no Guest RT or linear memory).
use crate::{
    host_abi::append_host_imports,
    plan::{Key, Plan, Special},
    types::{Manifest, TY_ANY_ARR, TY_STR, TypeRegistry, ref_abstract, ref_concrete},
};
use std::collections::BTreeMap;
use telora_core::mir::{HirKind, Mir, SealedExecutable};
use wasm_encoder::{
    AbstractHeapType, CodeSection, ConstExpr, DataCountSection, DataSection, ElementSection,
    Elements, ExportKind, ExportSection, Function, FunctionSection, GlobalSection, GlobalType,
    ImportSection, Instruction as I, Module, ValType,
};

#[derive(Default)]
pub struct PassiveData {
    pub segments: Vec<Vec<u8>>,
    pub intern: BTreeMap<Vec<u8>, u32>,
}

impl PassiveData {
    pub fn intern(&mut self, bytes: &[u8]) -> u32 {
        if let Some(&idx) = self.intern.get(bytes) {
            return idx;
        }
        let idx = self.segments.len() as u32;
        self.segments.push(bytes.to_vec());
        self.intern.insert(bytes.to_vec(), idx);
        idx
    }
}

/// Wasm global indices:
/// 0: GLOBAL_DECODE_MSG = (mut (ref null $Str))
/// 1: GLOBAL_DECODE_SUBJ = (mut i64)
/// 2: GLOBAL_DECODE_BLAME = (mut i32)
/// 3: GLOBAL_PARSE_DEPTH = (mut i32)
/// 4..: per-demand `(val: (ref null $T), state: i32)`
pub const GLOBAL_DECODE_MSG: u32 = 0;
pub const GLOBAL_DECODE_SUBJ: u32 = 1;
pub const GLOBAL_DECODE_BLAME: u32 = 2;
pub const GLOBAL_PARSE_DEPTH: u32 = 3;
pub const FIRST_DEMAND_GLOBAL: u32 = 4;

#[inline]
pub fn demand_value_global(slot: u32) -> u32 {
    FIRST_DEMAND_GLOBAL + slot * 2
}

#[inline]
pub fn demand_state_global(slot: u32) -> u32 {
    FIRST_DEMAND_GLOBAL + slot * 2 + 1
}

pub struct CompiledGcModule {
    pub wasm_bytes: Vec<u8>,
    pub manifest: Manifest,
}

pub fn compile_export(executable: &SealedExecutable<'_>) -> Result<CompiledGcModule, String> {
    let mir = executable.sealed_mir().mir();
    let mut types = TypeRegistry::build(mir)?;
    let plan = Plan::new(executable, &mut types)?;
    let root_ty = plan.root.result_type(mir)?;
    let manifest = types.build_manifest(mir, root_ty);

    let mut imports = ImportSection::new();
    append_host_imports(&mut types, &mut imports);

    // Reserve function types for all planned functions + __telora_root + optional __telora_val_witness
    let mut key_type_indices = Vec::with_capacity(plan.functions.len());
    for &key in plan.functions.keys() {
        let ty_idx = function_type_index(mir, &mut types, key)?;
        key_type_indices.push((key, ty_idx));
    }
    let root_ret_ty = types.valtype(root_ty, true);
    let root_fn_ty = types.alloc_fn_type(vec![], vec![root_ret_ty]);

    let witness_fn_ty = build_witness_type(&manifest, &mut types);

    let mut functions = FunctionSection::new();
    for &(_, ty_idx) in &key_type_indices {
        functions.function(ty_idx);
    }
    let root_fn_idx = crate::host_abi::HOST_IMPORT_COUNT + plan.functions.len() as u32;
    functions.function(root_fn_ty);
    let witness_fn_idx = witness_fn_ty.map(|ty_idx| {
        let idx = root_fn_idx + 1;
        functions.function(ty_idx);
        idx
    });

    // Globals
    let mut globals = GlobalSection::new();
    globals.global(
        GlobalType {
            val_type: ref_concrete(true, TY_STR),
            mutable: true,
            shared: false,
        },
        &ConstExpr::ref_null(wasm_encoder::HeapType::Concrete(TY_STR)),
    );
    globals.global(
        GlobalType {
            val_type: ValType::I64,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i64_const(0),
    );
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(0),
    );
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(0),
    );

    let mut demand_keys: Vec<(u32, Key)> = plan.demands.iter().map(|(&k, &slot)| (slot, k)).collect();
    demand_keys.sort_by_key(|(slot, _)| *slot);
    for (_, key) in demand_keys {
        let rty = key.result_type(mir)?;
        let val_ty = types.valtype(rty, true);
        let heap_ty = match val_ty {
            ValType::Ref(rt) => rt.heap_type,
            _ => wasm_encoder::HeapType::Abstract {
                shared: false,
                ty: AbstractHeapType::Any,
            },
        };
        globals.global(
            GlobalType {
                val_type: val_ty,
                mutable: true,
                shared: false,
            },
            &ConstExpr::ref_null(heap_ty),
        );
        globals.global(
            GlobalType {
                val_type: ValType::I32,
                mutable: true,
                shared: false,
            },
            &ConstExpr::i32_const(0),
        );
    }

    let mut exports = ExportSection::new();
    exports.export("__telora_root", ExportKind::Func, root_fn_idx);
    if let Some(w_idx) = witness_fn_idx {
        exports.export("__telora_val_witness", ExportKind::Func, w_idx);
    }

    let mut elements = ElementSection::new();
    if !plan.declared_funcs.is_empty() {
        let list: Vec<u32> = plan.declared_funcs.iter().copied().collect();
        elements.declared(Elements::Functions(list.into()));
    }

    let mut data_pool = PassiveData::default();
    let mut code = CodeSection::new();
    for &(key, _) in &key_type_indices {
        let func = crate::emit::compile_function(mir, &plan, &types, &mut data_pool, key)?;
        code.function(&func);
    }

    // Emit __telora_root(): calls demand function for plan.root
    let mut root_func = Function::new([]);
    let root_demand_fn = plan.functions[&plan.root];
    root_func.instruction(&I::Call(root_demand_fn));
    root_func.instruction(&I::End);
    code.function(&root_func);

    if witness_fn_ty.is_some() {
        let mut wf = Function::new([]);
        wf.instruction(&I::Unreachable);
        wf.instruction(&I::End);
        code.function(&wf);
    }

    let type_sec = types.encode_type_section();
    let mut module = Module::new();
    module.section(&type_sec);
    module.section(&imports);
    module.section(&functions);
    module.section(&globals);
    module.section(&exports);
    if !plan.declared_funcs.is_empty() {
        module.section(&elements);
    }
    if !data_pool.segments.is_empty() {
        module.section(&DataCountSection {
            count: data_pool.segments.len() as u32,
        });
    }
    module.section(&code);
    if !data_pool.segments.is_empty() {
        let mut data = DataSection::new();
        for seg in &data_pool.segments {
            data.passive(seg.iter().copied());
        }
        module.section(&data);
    }

    Ok(CompiledGcModule {
        wasm_bytes: module.finish(),
        manifest,
    })
}

fn function_type_index(
    mir: &Mir,
    types: &mut TypeRegistry,
    key: Key,
) -> Result<u32, String> {
    match key.special {
        Special::Equal(ty) => {
            let vt = types.valtype(ty, false);
            Ok(types.alloc_fn_type(vec![vt, vt], vec![ValType::I32]))
        }
        Special::Encode(src, dst) => {
            let s = types.valtype(src, false);
            let d = types.valtype(dst, true);
            Ok(types.alloc_fn_type(vec![s, ValType::I64], vec![d]))
        }
        Special::Decode(src, dst) | Special::DecodeVariant(src, dst, _) => {
            let path = ref_concrete(false, TY_STR);
            let s = types.valtype(src, false);
            let d = types.valtype(dst, true);
            Ok(types.alloc_fn_type(vec![path, s, ValType::I64], vec![d]))
        }
        Special::Parse(target) => {
            let path = ref_concrete(false, TY_STR);
            let inp = ref_concrete(false, TY_STR);
            let d = types.valtype(target, true);
            Ok(types.alloc_fn_type(vec![path, inp, ValType::I64], vec![d]))
        }
        _ if key.callable => {
            let fn_ty = key.ty(mir, key.node)?;
            if let Some(sig) = types.layouts[fn_ty.index()].sig_type {
                return Ok(sig);
            }
            if matches!(mir.hir[key.node.index()].kind, HirKind::Closure)
                || crate::plan::native_identity(mir, key.node).is_some()
            {
                return Err(format!("WasmGC: callable {:?} lacks Function sig_type", key));
            }
            Err(format!("WasmGC: missing signature for callable {key:?}"))
        }
        _ => {
            let rty = key.result_type(mir)?;
            let ret = types.valtype(rty, true);
            Ok(types.alloc_fn_type(vec![], vec![ret]))
        }
    }
}

fn build_witness_type(manifest: &Manifest, types: &mut TypeRegistry) -> Option<u32> {
    let vty = manifest.value_type?;
    let info = &manifest.types[vty as usize];
    let variant_wasm = |name: &str| -> Option<u32> {
        info.variants
            .iter()
            .find(|v| v.name == name)
            .map(|v| v.wasm_type)
    };
    let v_none = variant_wasm("None")?;
    let v_true = variant_wasm("True")?;
    let v_false = variant_wasm("False")?;
    let v_int = variant_wasm("Int")?;
    let v_float = variant_wasm("Float")?;
    let v_string = variant_wasm("String")?;
    let v_array = variant_wasm("Array")?;
    let v_object = variant_wasm("Object")?;

    let arr_ty_id = info.variants.iter().find(|v| v.name == "Array")?.payload?;
    let arr_info = &manifest.types[arr_ty_id as usize];
    let arr_val_view = arr_info.wasm_type?;
    let arr_val_backing = arr_info.backing_type?;

    let obj_ty_id = info.variants.iter().find(|v| v.name == "Object")?.payload?;
    let obj_info = &manifest.types[obj_ty_id as usize];
    let dict_val = obj_info.wasm_type?;
    let dict_keys_backing = obj_info.backing_type?;
    let dict_vals_backing = obj_info.backing_val_type?;

    let params = [
        v_none,
        v_true,
        v_false,
        v_int,
        v_float,
        v_string,
        v_array,
        v_object,
        arr_val_view,
        arr_val_backing,
        dict_val,
        dict_keys_backing,
        dict_vals_backing,
    ]
    .into_iter()
    .map(|idx| ref_concrete(false, idx))
    .collect();
    let _ = (TY_ANY_ARR, ref_abstract(true, AbstractHeapType::Any));
    Some(types.alloc_fn_type(params, vec![]))
}
