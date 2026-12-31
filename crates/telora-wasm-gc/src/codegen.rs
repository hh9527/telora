//! Pure WasmGC module assembler (no Guest RT or linear memory).
use crate::{
    host_abi::{IMP_SET_INIT_ROOT, append_host_imports},
    plan::{Key, Plan, Special},
    sdk::SdkOpKind,
    types::{
        DataModuleInfo, GlobalInfo, Manifest, REC_BASE, TY_ANY_ARR, TY_BYTES, TY_STR, TypeKind,
        TypeRegistry, ref_abstract, ref_concrete,
    },
};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{HirKind, Mir, ModuleKind, SealedExecutable, SymbolId, TypeConstructor as T, TypeId};
use wasm_encoder::{
    AbstractHeapType, CodeSection, ConstExpr, CustomSection, DataCountSection, DataSection,
    ElementSection, Elements, ExportKind, ExportSection, Function, FunctionSection, GlobalSection,
    GlobalType, HeapType, ImportSection, Instruction as I, MemorySection, MemoryType, Module,
    ValType,
};

#[derive(Default)]
pub struct PassiveData {
    pub segments: Vec<Vec<u8>>,
    pub intern: BTreeMap<Vec<u8>, u32>,
    pub const_bytes_base: u32,
    pub const_bytes: Vec<Vec<u8>>,
    pub const_bytes_map: BTreeMap<Vec<u8>, u32>,
}

impl PassiveData {
    pub fn new(const_bytes_base: u32) -> Self {
        Self {
            segments: Vec::new(),
            intern: BTreeMap::new(),
            const_bytes_base,
            const_bytes: Vec::new(),
            const_bytes_map: BTreeMap::new(),
        }
    }

    pub fn intern(&mut self, bytes: &[u8]) -> u32 {
        if let Some(&idx) = self.intern.get(bytes) {
            return idx;
        }
        let idx = self.segments.len() as u32;
        self.segments.push(bytes.to_vec());
        self.intern.insert(bytes.to_vec(), idx);
        idx
    }

    pub fn intern_const_bytes(&mut self, bytes: &[u8]) -> u32 {
        if let Some(&idx) = self.const_bytes_map.get(bytes) {
            return self.const_bytes_base + idx;
        }
        let idx = self.const_bytes.len() as u32;
        self.const_bytes.push(bytes.to_vec());
        self.const_bytes_map.insert(bytes.to_vec(), idx);
        self.const_bytes_base + idx
    }
}

/// Wasm global indices:
/// 0: GLOBAL_DECODE_MSG = (mut (ref null $Str))
/// 1: GLOBAL_DECODE_SUBJ = (mut i64)
/// 2: GLOBAL_DECODE_BLAME = (mut i32)
/// 3: GLOBAL_PARSE_DEPTH = (mut i32)
/// 4: GLOBAL_CALL_DEPTH = (mut i32)
/// 5..: per-demand `(val: (ref null $T), state: i32)`
pub const GLOBAL_DECODE_MSG: u32 = 0;
pub const GLOBAL_DECODE_SUBJ: u32 = 1;
pub const GLOBAL_DECODE_BLAME: u32 = 2;
pub const GLOBAL_PARSE_DEPTH: u32 = 3;
pub const GLOBAL_CALL_DEPTH: u32 = 4;
pub const FIRST_DEMAND_GLOBAL: u32 = 5;

#[inline]
pub fn demand_value_global(slot: u32) -> u32 {
    FIRST_DEMAND_GLOBAL + slot * 2
}

#[inline]
pub fn demand_state_global(slot: u32) -> u32 {
    FIRST_DEMAND_GLOBAL + slot * 2 + 1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompileMode {
    Export,
    Transient,
    Check,
    Tests,
    Service,
    Sdk,
}

pub struct CompiledGcModule {
    pub wasm_bytes: Vec<u8>,
    pub manifest: Manifest,
}

pub fn compile_export(executable: &SealedExecutable<'_>) -> Result<CompiledGcModule, String> {
    compile_with_mode(executable, CompileMode::Export)
}

pub fn compile_transient(executable: &SealedExecutable<'_>) -> Result<CompiledGcModule, String> {
    compile_with_mode(executable, CompileMode::Transient)
}

pub fn compile_check(executable: &SealedExecutable<'_>) -> Result<CompiledGcModule, String> {
    compile_with_mode(executable, CompileMode::Check)
}

pub fn compile_tests(executable: &SealedExecutable<'_>) -> Result<CompiledGcModule, String> {
    compile_with_mode(executable, CompileMode::Tests)
}

pub fn compile_service(executable: &SealedExecutable<'_>) -> Result<CompiledGcModule, String> {
    compile_with_mode(executable, CompileMode::Service)
}

pub fn compile_sdk(
    executable: &SealedExecutable<'_>,
    runtime_ops: &[(SymbolId, SdkOpKind)],
    stage0_symbols: &[SymbolId],
) -> Result<CompiledGcModule, String> {
    compile_with_mode_and_sdk(executable, CompileMode::Sdk, runtime_ops, stage0_symbols)
}

struct ServiceContract {
    plan_w: u32,
    init_clo_w: u32,
    init_sig_w: u32,
    ctx_w: u32,
    dict_w: u32,
    handler_clo_w: u32,
    handler_sig_w: u32,
    value_w: u32,
}

fn validate_service_contract(
    mir: &Mir,
    types: &TypeRegistry,
    manifest: &Manifest,
    root_ty: TypeId,
) -> Result<ServiceContract, String> {
    let entry = &manifest.types[root_ty.index()];
    if entry.kind != TypeKind::Tuple || entry.fields.len() != 2 {
        return Err("WasmGC: service entry requires the sealed Plan tuple".into());
    }
    let names_ty = &manifest.types[entry.fields[0].ty as usize];
    if names_ty.kind != TypeKind::Array
        || names_ty
            .elem
            .is_none_or(|e| manifest.types[e as usize].kind != TypeKind::String)
    {
        return Err("WasmGC: service Plan sources require Array(String)".into());
    }
    let init_fn_ty = entry.fields[1].ty as usize;
    let init_args = &mir.types[init_fn_ty].arguments;
    if mir.types[init_fn_ty].constructor != T::Function || init_args.len() != 2 {
        return Err("WasmGC: service initializer requires Fn(Context) -> Handler".into());
    }
    let ctx_ty = init_args[0].index();
    let ctx = &manifest.types[ctx_ty];
    if ctx.kind != TypeKind::Record
        || ctx.fields.len() != 1
        || ctx.fields[0].name != "sources"
    {
        return Err("WasmGC: invalid sealed service Context".into());
    }
    let dict_ty = ctx.fields[0].ty as usize;
    let dict = &manifest.types[dict_ty];
    if dict.kind != TypeKind::Dict
        || dict
            .key
            .is_none_or(|k| manifest.types[k as usize].kind != TypeKind::String)
        || dict.elem != manifest.value_type
    {
        return Err("WasmGC: service Context requires sources: Dict(Value)".into());
    }
    let handler_ty = init_args[1].index();
    let handler_args = &mir.types[handler_ty].arguments;
    if mir.types[handler_ty].constructor != T::Function
        || handler_args.len() != 2
        || Some(handler_args[0].index() as u32) != manifest.value_type
        || manifest.types[handler_args[1].index()].kind != TypeKind::String
    {
        return Err("WasmGC: service Handler requires Fn(Value) -> String".into());
    }
    let vty = manifest.value_type.ok_or("WasmGC: missing Value type")?;
    Ok(ServiceContract {
        plan_w: entry.wasm_type.ok_or("WasmGC: Plan lacks wasm_type")?,
        init_clo_w: types.layouts[init_fn_ty]
            .wasm_type
            .ok_or("WasmGC: init closure lacks wasm_type")?,
        init_sig_w: types.layouts[init_fn_ty]
            .sig_type
            .ok_or("WasmGC: init closure lacks sig_type")?,
        ctx_w: ctx.wasm_type.ok_or("WasmGC: Context lacks wasm_type")?,
        dict_w: dict.wasm_type.ok_or("WasmGC: Dict lacks wasm_type")?,
        handler_clo_w: types.layouts[handler_ty]
            .wasm_type
            .ok_or("WasmGC: handler closure lacks wasm_type")?,
        handler_sig_w: types.layouts[handler_ty]
            .sig_type
            .ok_or("WasmGC: handler closure lacks sig_type")?,
        value_w: manifest.types[vty as usize]
            .wasm_type
            .ok_or("WasmGC: Value lacks wasm_type")?,
    })
}

pub fn compile_with_mode(
    executable: &SealedExecutable<'_>,
    mode: CompileMode,
) -> Result<CompiledGcModule, String> {
    compile_with_mode_and_sdk(executable, mode, &[], &[])
}

pub fn compile_with_mode_and_sdk(
    executable: &SealedExecutable<'_>,
    mode: CompileMode,
    sdk_ops: &[(SymbolId, SdkOpKind)],
    sdk_stage0: &[SymbolId],
) -> Result<CompiledGcModule, String> {
    let mir = executable.sealed_mir().mir();
    let mut types = TypeRegistry::build_for_executable(executable)?;
    let emit_js_trampolines = matches!(
        mode,
        CompileMode::Export | CompileMode::Service | CompileMode::Sdk
    );
    let plan = Plan::new_with_sdk_and_js(executable, &mut types, sdk_ops, sdk_stage0, emit_js_trampolines)?;
    let root_ty = plan.root.result_type(mir)?;
    let mut manifest = types.build_manifest(mir, root_ty);

    // Populate globals and data modules into Manifest
    for (&sym, &key) in &plan.globals {
        let def = &mir.symbols[sym.index()];
        let def_mod_name = def
            .module
            .map(|m| mir.modules[m.index()].name.as_str())
            .unwrap_or("");
        let decl_mod = mir.hir[key.node.index()].module;
        let demand_slot = plan.demands[&key];
        let ty = key.ty(mir, key.node)?.index() as u32;
        if mir.modules[decl_mod.index()].kind == ModuleKind::Data {
            manifest.data_modules.push(DataModuleInfo {
                symbol: sym.index() as u32,
                name: def_mod_name.to_owned(),
                demand_slot,
                ty,
            });
        }
        let loc = crate::loc::pack_loc(mir.hir[key.node.index()].location).unwrap_or(0);
        let (g_name, g_mod, g_short) = if mode == CompileMode::Sdk {
            (
                format!("sdk_global_{demand_slot}"),
                String::new(),
                String::new(),
            )
        } else {
            (
                format!("{def_mod_name}::{}", def.name),
                def_mod_name.to_owned(),
                def.name.clone(),
            )
        };
        manifest.globals.push(GlobalInfo {
            symbol: sym.index() as u32,
            name: g_name,
            module: g_mod,
            short_name: g_short,
            node: key.node.index() as u32,
            loc,
            demand_slot,
            ty,
        });
    }

    let service_contract = if mode == CompileMode::Service {
        Some(validate_service_contract(mir, &types, &manifest, root_ty)?)
    } else {
        None
    };

    // Seed arg witness types when root is a 1-arg Function (for Stage 0 AutoImpl / JSON callers)
    // or for in-SDK Stage 0 entry parameter types in CompileMode::Sdk.
    let apply_root_sig = if matches!(mode, CompileMode::Export | CompileMode::Transient)
        && mir.types[root_ty.index()].constructor == T::Function
        && mir.types[root_ty.index()].arguments.len() == 2
    {
        let arg_ty = mir.types[root_ty.index()].arguments[0];
        let mut set = BTreeSet::new();
        collect_witness_types(&manifest, arg_ty.index() as u32, &mut BTreeSet::new(), &mut set);
        manifest.arg_witness_types = set.into_iter().collect();
        Some((arg_ty, types.layouts[root_ty.index()].wasm_type.unwrap(), types.layouts[root_ty.index()].sig_type.unwrap()))
    } else if mode == CompileMode::Sdk && !sdk_stage0.is_empty() {
        let mut visited = BTreeSet::new();
        let mut set = BTreeSet::new();
        for &s0_sym in sdk_stage0 {
            let key = *plan
                .globals
                .get(&s0_sym)
                .ok_or("WasmGC SDK stage0 function missing from sealed plan")?;
            let fn_ty = key.ty(mir, key.node)?;
            if mir.types[fn_ty.index()].constructor == T::Function
                && mir.types[fn_ty.index()].arguments.len() == 2
            {
                let arg_ty = mir.types[fn_ty.index()].arguments[0];
                collect_witness_types(&manifest, arg_ty.index() as u32, &mut visited, &mut set);
            }
        }
        manifest.arg_witness_types = set.into_iter().collect();
        None
    } else {
        None
    };

    let any_opt = ref_abstract(true, AbstractHeapType::Any);
    let mut imports = ImportSection::new();
    append_host_imports(&mut types, &mut imports);

    let mut key_type_indices = Vec::with_capacity(plan.functions.len());
    for &key in plan.functions.keys() {
        let ty_idx = function_type_index(mir, &mut types, key)?;
        key_type_indices.push((key, ty_idx));
    }

    struct Helper {
        name: &'static str,
        ty_idx: u32,
        func: Function,
    }
    let any_heap = HeapType::Abstract {
        shared: false,
        ty: AbstractHeapType::Any,
    };
    let mut helpers: Vec<Helper> = Vec::new();

    // Non-root demand slots sorted by slot index for eager global initialization.
    let mut non_root_demands: Vec<(u32, u32)> = plan
        .demands
        .iter()
        .filter(|&(&k, _)| k != plan.root)
        .map(|(&k, &slot)| (slot, plan.functions[&k]))
        .collect();
    non_root_demands.sort_by_key(|(slot, _)| *slot);

    // __telora_root() -> root_ty
    let root_ret_ty = types.valtype(root_ty, true);
    let root_fn_ty = types.alloc_fn_type(vec![], vec![root_ret_ty]);
    let mut root_func = Function::new([]);
    if matches!(mode, CompileMode::Export | CompileMode::Transient) {
        for &(slot, fn_idx) in &non_root_demands {
            root_func.instruction(&I::I32Const(0));
            root_func.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
            root_func.instruction(&I::Call(fn_idx));
            root_func.instruction(&I::Drop);
            root_func.instruction(&I::GlobalGet(demand_state_global(slot)));
            root_func.instruction(&I::I32Const(3));
            root_func.instruction(&I::I32Eq);
            root_func.instruction(&I::If(wasm_encoder::BlockType::Empty));
            if root_ret_ty == ValType::I32 {
                root_func.instruction(&I::I32Const(0));
            } else {
                let hty = match root_ret_ty {
                    ValType::Ref(rt) => rt.heap_type,
                    _ => any_heap,
                };
                root_func.instruction(&I::RefNull(hty));
            }
            root_func.instruction(&I::Return);
            root_func.instruction(&I::End);
        }
    }
    root_func.instruction(&I::Call(plan.functions[&plan.root]));
    root_func.instruction(&I::End);
    helpers.push(Helper {
        name: "__telora_root",
        ty_idx: root_fn_ty,
        func: root_func,
    });

    // Optional __telora_val_witness
    if let Some(witness_fn_ty) = build_witness_type(&manifest, &mut types) {
        let mut wf = Function::new([]);
        wf.instruction(&I::Unreachable);
        wf.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_val_witness",
            ty_idx: witness_fn_ty,
            func: wf,
        });
    }

    // Optional __telora_arg_witness
    if !manifest.arg_witness_types.is_empty() {
        let params: Vec<ValType> = manifest
            .arg_witness_types
            .iter()
            .map(|&idx| ref_concrete(false, idx))
            .collect();
        let ty_idx = types.alloc_fn_type(params, vec![]);
        let mut af = Function::new([]);
        af.instruction(&I::Unreachable);
        af.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_arg_witness",
            ty_idx,
            func: af,
        });
    }

    // __telora_inject_data(symbol: i32, val: (ref null any)) -> i32
    {
        let ty_idx = types.alloc_fn_type(vec![ValType::I32, any_opt], vec![ValType::I32]);
        let mut f = Function::new([]);
        for dm in &manifest.data_modules {
            let vg = demand_value_global(dm.demand_slot);
            let sg = demand_state_global(dm.demand_slot);
            let heap_ty = match manifest.types[dm.ty as usize].wasm_type {
                Some(w) => HeapType::Concrete(w),
                None => HeapType::Abstract {
                    shared: false,
                    ty: AbstractHeapType::Any,
                },
            };
            f.instruction(&I::LocalGet(0));
            f.instruction(&I::I32Const(dm.symbol as i32));
            f.instruction(&I::I32Eq);
            f.instruction(&I::If(wasm_encoder::BlockType::Empty));
            f.instruction(&I::GlobalGet(sg));
            f.instruction(&I::If(wasm_encoder::BlockType::Empty));
            f.instruction(&I::I32Const(0));
            f.instruction(&I::Return);
            f.instruction(&I::End);
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::RefCastNonNull(heap_ty));
            f.instruction(&I::GlobalSet(vg));
            f.instruction(&I::I32Const(2));
            f.instruction(&I::GlobalSet(sg));
            f.instruction(&I::I32Const(1));
            f.instruction(&I::Return);
            f.instruction(&I::End);
        }
        f.instruction(&I::I32Const(0));
        f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_inject_data",
            ty_idx,
            func: f,
        });
    }

    // __telora_get_global(symbol: i32) -> (ref null any)
    {
        let ty_idx = types.alloc_fn_type(vec![ValType::I32], vec![any_opt]);
        let mut f = Function::new([]);
        for (&sym, &key) in &plan.globals {
            let fn_idx = plan.functions[&key];
            f.instruction(&I::LocalGet(0));
            f.instruction(&I::I32Const(sym.index() as i32));
            f.instruction(&I::I32Eq);
            f.instruction(&I::If(wasm_encoder::BlockType::Empty));
            f.instruction(&I::Call(fn_idx));
            f.instruction(&I::Return);
            f.instruction(&I::End);
        }
        f.instruction(&I::RefNull(any_heap));
        f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_get_global",
            ty_idx,
            func: f,
        });
    }

    // Optional __telora_apply_root(arg: (ref null any)) -> (ref null any)
    if let Some((arg_ty, clo_w, sig_w)) = apply_root_sig {
        let ty_idx = types.alloc_fn_type(vec![any_opt], vec![any_opt]);
        let clo_local = 1u32;
        let mut f = Function::new([(1, ref_concrete(true, clo_w))]);
        f.instruction(&I::Call(plan.functions[&plan.root]));
        f.instruction(&I::LocalTee(clo_local));
        f.instruction(&I::RefIsNull);
        f.instruction(&I::If(wasm_encoder::BlockType::Empty));
        f.instruction(&I::RefNull(any_heap));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        let arg_heap = match types.wasm_type(arg_ty) {
            Some(w) => HeapType::Concrete(w),
            None => HeapType::Abstract {
                shared: false,
                ty: AbstractHeapType::Any,
            },
        };
        f.instruction(&I::LocalGet(clo_local));
        f.instruction(&I::StructGet {
            struct_type_index: clo_w,
            field_index: 2,
        });
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(arg_heap));
        f.instruction(&I::I64Const(0));
        f.instruction(&I::LocalGet(clo_local));
        f.instruction(&I::StructGet {
            struct_type_index: clo_w,
            field_index: 1,
        });
        f.instruction(&I::RefAsNonNull);
        f.instruction(&I::CallRef(sig_w));
        f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_apply_root",
            ty_idx,
            func: f,
        });
    }

    // Optional __telora_check() -> i32 (1 = all succeeded, 0 = some failed in Tests mode)
    if matches!(mode, CompileMode::Check | CompileMode::Tests) {
        let ty_idx = types.alloc_fn_type(vec![], vec![ValType::I32]);
        let mut f = Function::new([]);
        let mut slot_to_global = BTreeMap::new();
        for (gi, g) in manifest.globals.iter().enumerate() {
            slot_to_global.insert(g.demand_slot, gi as i32);
        }
        let mut demand_slots: Vec<(u32, u32)> = plan
            .demands
            .iter()
            .map(|(k, &slot)| (slot, plan.functions[k]))
            .collect();
        demand_slots.sort_by_key(|(slot, _)| *slot);
        for (slot, fn_idx) in demand_slots {
            let root_id = slot_to_global.get(&slot).copied().unwrap_or(-1);
            f.instruction(&I::I32Const(root_id));
            f.instruction(&I::Call(IMP_SET_INIT_ROOT));
            f.instruction(&I::I32Const(0));
            f.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
            f.instruction(&I::I32Const(0));
            f.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
            f.instruction(&I::Call(fn_idx));
            f.instruction(&I::Drop);
            if mode == CompileMode::Tests {
                f.instruction(&I::GlobalGet(demand_state_global(slot)));
                f.instruction(&I::I32Const(3));
                f.instruction(&I::I32Eq);
                f.instruction(&I::If(wasm_encoder::BlockType::Empty));
                f.instruction(&I::I32Const(-1));
                f.instruction(&I::Call(IMP_SET_INIT_ROOT));
                f.instruction(&I::I32Const(0));
                f.instruction(&I::Return);
                f.instruction(&I::End);
            }
        }
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Call(IMP_SET_INIT_ROOT));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_check",
            ty_idx,
            func: f,
        });
    }

    // Optional __telora_invoke0 / __telora_invoke1 for tests
    if mode == CompileMode::Tests {
        let ty0 = types.alloc_fn_type(vec![any_opt, ValType::I32], vec![any_opt]);
        let mut f0 = Function::new([]);
        f0.instruction(&I::I32Const(0));
        f0.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
        f0.instruction(&I::I32Const(0));
        f0.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
        for (i, ty) in mir.types.iter().enumerate() {
            if ty.constructor != T::Function || ty.arguments.len() != 1 {
                continue;
            }
            let Some(clo_w) = types.layouts[i].wasm_type else { continue };
            let Some(sig_w) = types.layouts[i].sig_type else { continue };
            f0.instruction(&I::LocalGet(1));
            f0.instruction(&I::I32Const(i as i32));
            f0.instruction(&I::I32Eq);
            f0.instruction(&I::If(wasm_encoder::BlockType::Empty));
            f0.instruction(&I::LocalGet(0));
            f0.instruction(&I::RefCastNonNull(HeapType::Concrete(clo_w)));
            f0.instruction(&I::StructGet {
                struct_type_index: clo_w,
                field_index: 2,
            });
            f0.instruction(&I::I64Const(0));
            f0.instruction(&I::LocalGet(0));
            f0.instruction(&I::RefCastNonNull(HeapType::Concrete(clo_w)));
            f0.instruction(&I::StructGet {
                struct_type_index: clo_w,
                field_index: 1,
            });
            f0.instruction(&I::RefAsNonNull);
            f0.instruction(&I::CallRef(sig_w));
            f0.instruction(&I::Return);
            f0.instruction(&I::End);
        }
        f0.instruction(&I::RefNull(any_heap));
        f0.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_invoke0",
            ty_idx: ty0,
            func: f0,
        });

        let ty1 = types.alloc_fn_type(vec![any_opt, ValType::I32, any_opt], vec![any_opt]);
        let mut f1 = Function::new([]);
        f1.instruction(&I::I32Const(0));
        f1.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
        f1.instruction(&I::I32Const(0));
        f1.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
        for (i, ty) in mir.types.iter().enumerate() {
            if ty.constructor != T::Function || ty.arguments.len() != 2 {
                continue;
            }
            let Some(clo_w) = types.layouts[i].wasm_type else { continue };
            let Some(sig_w) = types.layouts[i].sig_type else { continue };
            let Some(arg0_w) = types.layouts[ty.arguments[0].index()].wasm_type else {
                continue;
            };
            f1.instruction(&I::LocalGet(1));
            f1.instruction(&I::I32Const(i as i32));
            f1.instruction(&I::I32Eq);
            f1.instruction(&I::If(wasm_encoder::BlockType::Empty));
            f1.instruction(&I::LocalGet(0));
            f1.instruction(&I::RefCastNonNull(HeapType::Concrete(clo_w)));
            f1.instruction(&I::StructGet {
                struct_type_index: clo_w,
                field_index: 2,
            });
            f1.instruction(&I::LocalGet(2));
            f1.instruction(&I::RefCastNonNull(HeapType::Concrete(arg0_w)));
            f1.instruction(&I::I64Const(0));
            f1.instruction(&I::LocalGet(0));
            f1.instruction(&I::RefCastNonNull(HeapType::Concrete(clo_w)));
            f1.instruction(&I::StructGet {
                struct_type_index: clo_w,
                field_index: 1,
            });
            f1.instruction(&I::RefAsNonNull);
            f1.instruction(&I::CallRef(sig_w));
            f1.instruction(&I::Return);
            f1.instruction(&I::End);
        }
        f1.instruction(&I::RefNull(any_heap));
        f1.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_invoke1",
            ty_idx: ty1,
            func: f1,
        });
    }

    let handler_global_idx = service_contract
        .as_ref()
        .map(|_| FIRST_DEMAND_GLOBAL + (plan.demands.len() as u32) * 2);
    manifest.service_handler_global = handler_global_idx;

    if let Some(sc) = &service_contract {
        let hg = handler_global_idx.unwrap();
        // __telora_service_init(plan: (ref null any), sources_dict: (ref null any)) -> i32
        let init_ty = types.alloc_fn_type(vec![any_opt, any_opt], vec![ValType::I32]);
        let mut init_f = Function::new([
            (1, ref_concrete(true, sc.init_clo_w)),
            (1, ref_concrete(true, sc.handler_clo_w)),
        ]);
        let clo_l = 2u32;
        let res_l = 3u32;
        for &(slot, fn_idx) in &non_root_demands {
            init_f.instruction(&I::I32Const(0));
            init_f.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
            init_f.instruction(&I::Call(fn_idx));
            init_f.instruction(&I::Drop);
            init_f.instruction(&I::GlobalGet(demand_state_global(slot)));
            init_f.instruction(&I::I32Const(3));
            init_f.instruction(&I::I32Eq);
            init_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
            init_f.instruction(&I::I32Const(0));
            init_f.instruction(&I::Return);
            init_f.instruction(&I::End);
        }
        init_f.instruction(&I::LocalGet(0));
        init_f.instruction(&I::RefIsNull);
        init_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
        init_f.instruction(&I::I32Const(0));
        init_f.instruction(&I::Return);
        init_f.instruction(&I::End);
        init_f.instruction(&I::LocalGet(0));
        init_f.instruction(&I::RefCastNonNull(HeapType::Concrete(sc.plan_w)));
        init_f.instruction(&I::StructGet {
            struct_type_index: sc.plan_w,
            field_index: 2,
        });
        init_f.instruction(&I::LocalTee(clo_l));
        init_f.instruction(&I::RefIsNull);
        init_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
        init_f.instruction(&I::I32Const(0));
        init_f.instruction(&I::Return);
        init_f.instruction(&I::End);
        // Invoke init_clo(Context { sources: sources_dict })
        init_f.instruction(&I::LocalGet(clo_l));
        init_f.instruction(&I::StructGet {
            struct_type_index: sc.init_clo_w,
            field_index: 2,
        });
        init_f.instruction(&I::I64Const(0));
        init_f.instruction(&I::LocalGet(1));
        init_f.instruction(&I::RefCastNonNull(HeapType::Concrete(sc.dict_w)));
        init_f.instruction(&I::StructNew(sc.ctx_w));
        init_f.instruction(&I::I64Const(0));
        init_f.instruction(&I::LocalGet(clo_l));
        init_f.instruction(&I::StructGet {
            struct_type_index: sc.init_clo_w,
            field_index: 1,
        });
        init_f.instruction(&I::RefAsNonNull);
        init_f.instruction(&I::CallRef(sc.init_sig_w));
        init_f.instruction(&I::LocalTee(res_l));
        init_f.instruction(&I::RefIsNull);
        init_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
        init_f.instruction(&I::I32Const(0));
        init_f.instruction(&I::Return);
        init_f.instruction(&I::End);
        init_f.instruction(&I::LocalGet(res_l));
        init_f.instruction(&I::GlobalSet(hg));
        init_f.instruction(&I::I32Const(1));
        init_f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_service_init",
            ty_idx: init_ty,
            func: init_f,
        });

        // __telora_service_transform(input_val: (ref null any)) -> (ref null any)
        let xform_ty = types.alloc_fn_type(vec![any_opt], vec![any_opt]);
        let mut xform_f = Function::new([(1, ref_concrete(true, sc.handler_clo_w))]);
        let hl = 1u32;
        xform_f.instruction(&I::GlobalGet(hg));
        xform_f.instruction(&I::LocalTee(hl));
        xform_f.instruction(&I::RefIsNull);
        xform_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
        xform_f.instruction(&I::RefNull(any_heap));
        xform_f.instruction(&I::Return);
        xform_f.instruction(&I::End);
        xform_f.instruction(&I::LocalGet(hl));
        xform_f.instruction(&I::StructGet {
            struct_type_index: sc.handler_clo_w,
            field_index: 2,
        });
        xform_f.instruction(&I::LocalGet(0));
        xform_f.instruction(&I::RefCastNonNull(HeapType::Concrete(sc.value_w)));
        xform_f.instruction(&I::I64Const(0));
        xform_f.instruction(&I::LocalGet(hl));
        xform_f.instruction(&I::StructGet {
            struct_type_index: sc.handler_clo_w,
            field_index: 1,
        });
        xform_f.instruction(&I::RefAsNonNull);
        xform_f.instruction(&I::CallRef(sc.handler_sig_w));
        xform_f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_service_transform",
            ty_idx: xform_ty,
            func: xform_f,
        });

        // __telora_service_reset() -> ()
        let reset_ty = types.alloc_fn_type(vec![], vec![]);
        let mut reset_f = Function::new([]);
        reset_f.instruction(&I::RefNull(HeapType::Concrete(TY_STR)));
        reset_f.instruction(&I::GlobalSet(GLOBAL_DECODE_MSG));
        reset_f.instruction(&I::I64Const(0));
        reset_f.instruction(&I::GlobalSet(GLOBAL_DECODE_SUBJ));
        reset_f.instruction(&I::I32Const(0));
        reset_f.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
        reset_f.instruction(&I::I32Const(0));
        reset_f.instruction(&I::GlobalSet(GLOBAL_PARSE_DEPTH));
        reset_f.instruction(&I::I32Const(0));
        reset_f.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
        reset_f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_service_reset",
            ty_idx: reset_ty,
            func: reset_f,
        });
    }

    if mode == CompileMode::Sdk {
        let init_ty = types.alloc_fn_type(vec![], vec![ValType::I32]);
        let mut init_f = Function::new([]);
        let mut demand_slots: Vec<(u32, u32)> = plan
            .demands
            .iter()
            .map(|(k, &slot)| (slot, plan.functions[k]))
            .collect();
        demand_slots.sort_by_key(|(slot, _)| *slot);
        for (slot, fn_idx) in demand_slots {
            init_f.instruction(&I::I32Const(0));
            init_f.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
            init_f.instruction(&I::I32Const(0));
            init_f.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
            init_f.instruction(&I::Call(fn_idx));
            init_f.instruction(&I::Drop);
            init_f.instruction(&I::GlobalGet(demand_state_global(slot)));
            init_f.instruction(&I::I32Const(3));
            init_f.instruction(&I::I32Eq);
            init_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
            init_f.instruction(&I::I32Const(0));
            init_f.instruction(&I::Return);
            init_f.instruction(&I::End);
        }
        init_f.instruction(&I::I32Const(1));
        init_f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_sdk_init",
            ty_idx: init_ty,
            func: init_f,
        });

        let call_ty = types.alloc_fn_type(
            vec![ValType::I32, any_opt, any_opt, ValType::I64],
            vec![any_opt],
        );
        let mut locals = Vec::new();
        let dispatch_info = if !sdk_ops.is_empty() {
            let vty = types
                .value_type
                .ok_or("WasmGC SDK missing std::value::Value type")?;
            let value_w = types.infos[vty as usize]
                .wasm_type
                .ok_or("WasmGC SDK Value lacks wasm type")?;
            let arr_idx = types.layouts[vty as usize]
                .variant_names
                .iter()
                .position(|n| n == "Array")
                .ok_or("WasmGC SDK Value lacks Array variant")?;
            let arr_var_w = types.layouts[vty as usize].variant_types[arr_idx];
            if let Some(&(first_staged_sym, _)) =
                sdk_ops.iter().find(|(_, k)| *k == SdkOpKind::StagedFn)
            {
                let first_key = *plan
                    .globals
                    .get(&first_staged_sym)
                    .ok_or("WasmGC SDK runtime op missing from sealed plan")?;
                let first_fn_ty = first_key.ty(mir, first_key.node)?;
                let clo_w = types.layouts[first_fn_ty.index()]
                    .wasm_type
                    .ok_or("WasmGC SDK runtime op lacks closure wasm type")?;
                locals.push((1u32, ref_concrete(true, clo_w)));
            }
            Some((vty, value_w, arr_var_w))
        } else {
            None
        };
        let mut call_f = Function::new(locals);
        call_f.instruction(&I::I32Const(0));
        call_f.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
        call_f.instruction(&I::I32Const(0));
        call_f.instruction(&I::GlobalSet(GLOBAL_PARSE_DEPTH));
        call_f.instruction(&I::I32Const(0));
        call_f.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
        if let Some((_, value_w, arr_var_w)) = dispatch_info {
            let clo_l = 4u32;
            for (idx, &(rt_sym, op_kind)) in sdk_ops.iter().enumerate() {
                let rt_key = *plan
                    .globals
                    .get(&rt_sym)
                    .ok_or("WasmGC SDK runtime op missing from sealed plan")?;
                call_f.instruction(&I::LocalGet(0));
                call_f.instruction(&I::I32Const(idx as i32));
                call_f.instruction(&I::I32Eq);
                call_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
                match op_kind {
                    SdkOpKind::StagedFn => {
                        let rt_fn_ty = rt_key.ty(mir, rt_key.node)?;
                        let clo_w = types.layouts[rt_fn_ty.index()]
                            .wasm_type
                            .ok_or("WasmGC SDK runtime op lacks closure wasm type")?;
                        let sig_w = types.layouts[rt_fn_ty.index()]
                            .sig_type
                            .ok_or("WasmGC SDK runtime op lacks sig_type")?;
                        call_f.instruction(&I::Call(plan.functions[&rt_key]));
                        call_f.instruction(&I::LocalTee(clo_l));
                        call_f.instruction(&I::RefIsNull);
                        call_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
                        call_f.instruction(&I::RefNull(any_heap));
                        call_f.instruction(&I::Return);
                        call_f.instruction(&I::End);
                        call_f.instruction(&I::LocalGet(clo_l));
                        call_f.instruction(&I::StructGet {
                            struct_type_index: clo_w,
                            field_index: 2,
                        });
                        call_f.instruction(&I::LocalGet(1));
                        call_f.instruction(&I::RefCastNonNull(HeapType::Concrete(value_w)));
                        call_f.instruction(&I::LocalGet(2));
                        call_f.instruction(&I::RefCastNonNull(HeapType::Concrete(arr_var_w)));
                        call_f.instruction(&I::StructGet {
                            struct_type_index: arr_var_w,
                            field_index: 2,
                        });
                        call_f.instruction(&I::LocalGet(3));
                        call_f.instruction(&I::LocalGet(clo_l));
                        call_f.instruction(&I::StructGet {
                            struct_type_index: clo_w,
                            field_index: 1,
                        });
                        call_f.instruction(&I::RefAsNonNull);
                        call_f.instruction(&I::CallRef(sig_w));
                        call_f.instruction(&I::Return);
                    }
                    SdkOpKind::AbiExport => {
                        let wrapper_key = Key {
                            node: rt_key.node,
                            instance: None,
                            callable: true,
                            special: Special::SdkAbiWrapper(rt_sym),
                        };
                        let wrapper_fn = *plan
                            .functions
                            .get(&wrapper_key)
                            .ok_or("WasmGC SDK abi_export wrapper missing from plan")?;
                        call_f.instruction(&I::LocalGet(2));
                        call_f.instruction(&I::RefCastNonNull(HeapType::Concrete(value_w)));
                        call_f.instruction(&I::LocalGet(3));
                        call_f.instruction(&I::Call(wrapper_fn));
                        call_f.instruction(&I::Return);
                    }
                }
                call_f.instruction(&I::End);
            }
        }
        call_f.instruction(&I::RefNull(any_heap));
        call_f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_sdk_call",
            ty_idx: call_ty,
            func: call_f,
        });

        let s0_call_ty = types.alloc_fn_type(vec![ValType::I32, any_opt], vec![any_opt]);
        let mut clo_local_map: BTreeMap<u32, u32> = BTreeMap::new();
        let mut s0_locals: Vec<(u32, ValType)> = Vec::new();
        let mut next_s0_local = 2u32;
        for &s0_sym in sdk_stage0 {
            let s0_key = *plan
                .globals
                .get(&s0_sym)
                .ok_or("WasmGC SDK stage0 function missing from sealed plan")?;
            let s0_fn_ty = s0_key.ty(mir, s0_key.node)?;
            let clo_w = types.layouts[s0_fn_ty.index()]
                .wasm_type
                .ok_or("WasmGC SDK stage0 fn lacks closure wasm type")?;
            if let std::collections::btree_map::Entry::Vacant(e) = clo_local_map.entry(clo_w) {
                e.insert(next_s0_local);
                s0_locals.push((1u32, ref_concrete(true, clo_w)));
                next_s0_local += 1;
            }
        }
        let mut s0_f = Function::new(s0_locals);
        s0_f.instruction(&I::I32Const(0));
        s0_f.instruction(&I::GlobalSet(GLOBAL_DECODE_BLAME));
        s0_f.instruction(&I::I32Const(0));
        s0_f.instruction(&I::GlobalSet(GLOBAL_PARSE_DEPTH));
        s0_f.instruction(&I::I32Const(0));
        s0_f.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
        for (idx, &s0_sym) in sdk_stage0.iter().enumerate() {
            let s0_key = *plan
                .globals
                .get(&s0_sym)
                .ok_or("WasmGC SDK stage0 function missing from sealed plan")?;
            let s0_fn_ty = s0_key.ty(mir, s0_key.node)?;
            if mir.types[s0_fn_ty.index()].constructor != T::Function
                || mir.types[s0_fn_ty.index()].arguments.len() != 2
            {
                return Err("WasmGC SDK stage0 function must take 1 argument".into());
            }
            let arg_ty = mir.types[s0_fn_ty.index()].arguments[0];
            let arg_heap = match types.wasm_type(arg_ty) {
                Some(w) => HeapType::Concrete(w),
                None => any_heap,
            };
            let clo_w = types.layouts[s0_fn_ty.index()]
                .wasm_type
                .ok_or("WasmGC SDK stage0 fn lacks closure wasm type")?;
            let sig_w = types.layouts[s0_fn_ty.index()]
                .sig_type
                .ok_or("WasmGC SDK stage0 fn lacks sig_type")?;
            let clo_l = clo_local_map[&clo_w];

            s0_f.instruction(&I::LocalGet(0));
            s0_f.instruction(&I::I32Const(idx as i32));
            s0_f.instruction(&I::I32Eq);
            s0_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
            s0_f.instruction(&I::Call(plan.functions[&s0_key]));
            s0_f.instruction(&I::LocalTee(clo_l));
            s0_f.instruction(&I::RefIsNull);
            s0_f.instruction(&I::If(wasm_encoder::BlockType::Empty));
            s0_f.instruction(&I::RefNull(any_heap));
            s0_f.instruction(&I::Return);
            s0_f.instruction(&I::End);
            s0_f.instruction(&I::LocalGet(clo_l));
            s0_f.instruction(&I::StructGet {
                struct_type_index: clo_w,
                field_index: 2,
            });
            s0_f.instruction(&I::LocalGet(1));
            s0_f.instruction(&I::RefCastNonNull(arg_heap));
            s0_f.instruction(&I::I64Const(0));
            s0_f.instruction(&I::LocalGet(clo_l));
            s0_f.instruction(&I::StructGet {
                struct_type_index: clo_w,
                field_index: 1,
            });
            s0_f.instruction(&I::RefAsNonNull);
            s0_f.instruction(&I::CallRef(sig_w));
            s0_f.instruction(&I::Return);
            s0_f.instruction(&I::End);
        }
        s0_f.instruction(&I::RefNull(any_heap));
        s0_f.instruction(&I::End);
        helpers.push(Helper {
            name: "__telora_sdk_stage0_call",
            ty_idx: s0_call_ty,
            func: s0_f,
        });
    }

    let emit_js_trampolines = matches!(
        mode,
        CompileMode::Export | CompileMode::Service | CompileMode::Sdk
    );
    if emit_js_trampolines {
        for t in crate::js_trampolines::build_js_trampolines(
            &mut types,
            &manifest,
            plan.service_diag_array_ty,
        ) {
            helpers.push(Helper {
                name: t.name,
                ty_idx: t.ty_idx,
                func: t.func,
            });
        }
    }

    let mut internal_helpers: Vec<_> =
        crate::runtime_helpers::build_internal_helpers(
            &mut types,
            plan.fn_bytes_eq,
            plan.fn_fmt_fill,
            plan.fn_fmt_eq,
        )
        .into_iter()
        .collect();
    if let Some(fn_val) = plan.fn_json_parse_val {
        internal_helpers.extend(crate::emit_json_parse::build_json_parse_helpers(
            &mut types,
            plan.fn_bytes_cmp,
            fn_val,
        )?);
    }
    if plan.fn_regex_dfa_match.is_some() {
        internal_helpers.push(crate::emit_regex_dfa::build_regex_dfa_helper(
            &mut types,
            &plan.regex_dfas,
        ));
    }
    if let (Some(fn_ensure), Some(fn_write_raw), Some(_fn_write_int), Some(fn_write_str)) = (
        plan.fn_json_buf_ensure,
        plan.fn_json_buf_write_raw,
        plan.fn_json_buf_write_int,
        plan.fn_json_buf_write_str,
    ) {
        internal_helpers.extend(crate::emit_json_encode::build_json_buf_helpers(
            &mut types,
            plan.fn_int_dec_len,
            plan.fn_write_int_bytes,
            fn_ensure,
            fn_write_raw,
        ));
        if let Some(fn_val) = plan.fn_json_stringify_val {
            internal_helpers.push(crate::emit_json_encode::build_json_stringify_value_helper(
                &mut types,
                fn_ensure,
                fn_write_raw,
                _fn_write_int,
                fn_write_str,
                fn_val,
            )?);
        }
    }
    if let (Some(fn_grow), Some(fn_lex_tok), Some(fn_lex_one), Some(fn_ensure)) = (
        plan.fn_par_grow_i32,
        plan.fn_par_lex_token,
        plan.fn_par_lex_one,
        plan.fn_par_ensure,
    ) {
        internal_helpers.extend(crate::emit_parser::build_parser_helpers(
            &mut types,
            fn_grow,
            fn_lex_tok,
            fn_lex_one,
            fn_ensure,
        ));
    }

    let first_helper_idx =
        crate::host_abi::HOST_IMPORT_COUNT + plan.functions.len() as u32 + internal_helpers.len() as u32;
    if emit_js_trampolines {
        let find_h = |target: &str| -> Option<u32> {
            helpers
                .iter()
                .position(|h| h.name == target)
                .map(|i| first_helper_idx + i as u32)
        };
        if let (Some(mem_ensure), Some(bytes_from_mem), Some(bytes_to_mem), Some(root)) = (
            find_h("__telora_gc_mem_ensure"),
            find_h("__telora_gc_bytes_from_mem"),
            find_h("__telora_gc_bytes_to_mem"),
            find_h("__telora_root"),
        ) {
            let refs = crate::js_json_trampolines::JsHelperRefs {
                mem_ensure,
                bytes_from_mem,
                bytes_to_mem,
                root,
                apply_root: find_h("__telora_apply_root"),
                sdk_call: find_h("__telora_sdk_call"),
                sdk_stage0_call: find_h("__telora_sdk_stage0_call"),
            };
            for t in crate::js_json_trampolines::build_js_json_trampolines(
                mir,
                &mut types,
                &plan,
                mode,
                root_ty,
                sdk_ops.len(),
                sdk_stage0,
                &refs,
            ) {
                helpers.push(Helper {
                    name: t.name,
                    ty_idx: t.ty_idx,
                    func: t.func,
                });
            }
        }
    }

    let mut functions = FunctionSection::new();
    for &(_, ty_idx) in &key_type_indices {
        functions.function(ty_idx);
    }
    for h in &internal_helpers {
        functions.function(h.ty_idx);
    }
    for h in &helpers {
        functions.function(h.ty_idx);
    }

    // Globals
    let mut globals = GlobalSection::new();
    globals.global(
        GlobalType {
            val_type: ref_concrete(true, TY_STR),
            mutable: true,
            shared: false,
        },
        &ConstExpr::ref_null(HeapType::Concrete(TY_STR)),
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
            _ => HeapType::Abstract {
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

    if let Some(sc) = &service_contract {
        globals.global(
            GlobalType {
                val_type: ref_concrete(true, sc.handler_clo_w),
                mutable: true,
                shared: false,
            },
            &ConstExpr::ref_null(HeapType::Concrete(sc.handler_clo_w)),
        );
    }

    let mut exports = ExportSection::new();
    for (idx, h) in helpers.iter().enumerate() {
        exports.export(h.name, ExportKind::Func, first_helper_idx + idx as u32);
    }
    if emit_js_trampolines {
        exports.export("__telora_gc_mem", ExportKind::Memory, 0);
    }

    let mut elements = ElementSection::new();
    if !plan.declared_funcs.is_empty() {
        let list: Vec<u32> = plan.declared_funcs.iter().copied().collect();
        elements.declared(Elements::Functions(list.into()));
    }

    let const_bytes_base =
        FIRST_DEMAND_GLOBAL + (plan.demands.len() as u32) * 2 + u32::from(service_contract.is_some());
    let mut data_pool = PassiveData::new(const_bytes_base);
    let mut code = CodeSection::new();
    for &(key, _) in &key_type_indices {
        let func = crate::emit::compile_function(mir, &plan, &types, &mut data_pool, key)?;
        code.function(&func);
    }
    for h in &internal_helpers {
        code.function(&h.func);
    }
    for h in &helpers {
        code.function(&h.func);
    }

    for bytes in &data_pool.const_bytes {
        let mut insns = Vec::with_capacity(bytes.len() + 1);
        for &b in bytes {
            insns.push(I::I32Const(i32::from(b)));
        }
        insns.push(I::ArrayNewFixed {
            array_type_index: crate::types::TY_BYTES,
            array_size: bytes.len() as u32,
        });
        globals.global(
            GlobalType {
                val_type: ref_concrete(false, crate::types::TY_BYTES),
                mutable: false,
                shared: false,
            },
            &ConstExpr::extended(insns),
        );
    }

    let type_sec = types.encode_type_section();
    let mut module = Module::new();
    module.section(&type_sec);
    module.section(&imports);
    module.section(&functions);
    if emit_js_trampolines {
        let mut memories = MemorySection::new();
        memories.memory(MemoryType {
            minimum: 1,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        });
        module.section(&memories);
    }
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

    if matches!(
        mode,
        CompileMode::Export | CompileMode::Service | CompileMode::Sdk
    ) {
        let manifest_json =
            serde_json::to_vec(&manifest).map_err(|e| format!("WasmGC manifest JSON: {e}"))?;
        module.section(&CustomSection {
            name: "telora.gc.manifest".into(),
            data: std::borrow::Cow::Owned(manifest_json),
        });
    }

    let wasm_bytes = module.finish();
    let run_validator = cfg!(debug_assertions)
        || matches!(
            mode,
            CompileMode::Export | CompileMode::Service | CompileMode::Sdk
        );
    if run_validator {
        let features = wasmparser::WasmFeatures::WASM2
            | wasmparser::WasmFeatures::GC
            | wasmparser::WasmFeatures::FUNCTION_REFERENCES
            | wasmparser::WasmFeatures::TAIL_CALL;
        if let Err(err) =
            wasmparser::Validator::new_with_features(features).validate_all(&wasm_bytes)
        {
            let mut culprit = String::new();
            let off = err.offset();
            let mut code_idx = 0usize;
            for payload in wasmparser::Parser::new(0).parse_all(&wasm_bytes).flatten() {
                if let wasmparser::Payload::CodeSectionEntry(body) = payload {
                    let r = body.range();
                    if off >= r.start && off <= r.end {
                        if let Some((key, _)) = key_type_indices.get(code_idx) {
                            let node = &mir.hir[key.node.index()];
                            culprit = format!(
                                " in key={key:?} kind={:?} loc={:?}",
                                node.kind, node.location
                            );
                        } else if let Some(h) =
                            helpers.get(code_idx.saturating_sub(key_type_indices.len()))
                        {
                            culprit = format!(" in helper={}", h.name);
                        }
                        break;
                    }
                    code_idx += 1;
                }
            }
            return Err(format!("WasmGC validation error: {err}{culprit}"));
        }
    }
    Ok(CompiledGcModule {
        wasm_bytes,
        manifest,
    })
}

fn collect_witness_types(
    manifest: &Manifest,
    ty_id: u32,
    visited: &mut BTreeSet<u32>,
    out: &mut BTreeSet<u32>,
) {
    if !visited.insert(ty_id) {
        return;
    }
    let Some(info) = manifest.types.get(ty_id as usize) else {
        return;
    };
    for idx in [info.wasm_type, info.backing_type, info.backing_val_type]
        .into_iter()
        .flatten()
    {
        if idx >= REC_BASE {
            out.insert(idx);
        }
    }
    for f in &info.fields {
        collect_witness_types(manifest, f.ty, visited, out);
    }
    for v in &info.variants {
        if v.wasm_type >= REC_BASE {
            out.insert(v.wasm_type);
        }
        if let Some(pty) = v.payload {
            collect_witness_types(manifest, pty, visited, out);
        }
    }
    if let Some(elem) = info.elem {
        collect_witness_types(manifest, elem, visited, out);
    }
    if let Some(key) = info.key {
        collect_witness_types(manifest, key, visited, out);
    }
}

fn function_type_index(
    mir: &Mir,
    types: &mut TypeRegistry,
    key: Key,
) -> Result<u32, String> {
    match key.special {
        Special::Unboxed => {
            let fn_ty = key.effective_ty(mir, key.node)?;
            let (&ret_ty, arg_tys) = mir.types[fn_ty.index()]
                .arguments
                .split_last()
                .ok_or("WasmGC: Special::Unboxed lacks return type")?;
            let mut params = Vec::with_capacity(arg_tys.len() + 1);
            for &arg in arg_tys {
                match mir.types[arg.index()].constructor {
                    T::Int => params.push(ValType::I64),
                    T::Bool => params.push(ValType::I32),
                    _ => params.push(types.valtype(arg, false)),
                }
            }
            params.push(ValType::I64);
            let res = match mir.types[ret_ty.index()].constructor {
                T::Int => vec![ValType::I64, ValType::I32],
                T::Bool => vec![ValType::I32, ValType::I32],
                _ => return Err("WasmGC: Special::Unboxed requires Int or Bool return".into()),
            };
            Ok(types.alloc_fn_type(params, res))
        }
        Special::StaticDecode(target) => {
            let b = ref_concrete(false, TY_BYTES);
            let c = ref_concrete(false, crate::types::TY_I32_ARR);
            let t = types.valtype(target, true);
            Ok(types.alloc_fn_type(vec![b, c, ValType::I64], vec![t]))
        }
        Special::JsonDecodeDirect(target) => {
            let b = ref_concrete(false, TY_BYTES);
            let t = types.valtype(target, true);
            Ok(types.alloc_fn_type(
                vec![b, ValType::I32, ValType::I32, ValType::I64],
                vec![t, ValType::I32],
            ))
        }
        Special::JsonEncodeDirect(src) => {
            let buf = ref_concrete(false, crate::types::TY_JSON_BUF);
            let s = types.valtype(src, false);
            Ok(types.alloc_fn_type(vec![buf, s, ValType::I64], vec![ValType::I32]))
        }
        Special::JsonSink => {
            let fn_ty = key.effective_ty(mir, key.node)?;
            let (&_, arg_tys) = mir.types[fn_ty.index()]
                .arguments
                .split_last()
                .ok_or("WasmGC: Special::JsonSink lacks return type")?;
            let mut params = Vec::with_capacity(arg_tys.len() + 2);
            for &arg in arg_tys {
                params.push(types.valtype(arg, false));
            }
            params.push(ref_concrete(false, crate::types::TY_JSON_BUF));
            params.push(ValType::I64);
            Ok(types.alloc_fn_type(params, vec![ValType::I32]))
        }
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
        Special::NeverCoerce(_, expected) => types.layouts[expected.index()]
            .sig_type
            .ok_or_else(|| format!("WasmGC: NeverCoerce target {expected:?} lacks sig_type")),
        Special::SdkAbiWrapper(_) => {
            let vty = types
                .value_type_id
                .ok_or("WasmGC: SdkAbiWrapper missing std::value::Value")?;
            Ok(types.alloc_fn_type(
                vec![types.valtype(vty, false), ValType::I64],
                vec![types.valtype(vty, true)],
            ))
        }
        _ if key.callable => {
            let fn_ty = key.effective_ty(mir, key.node)?;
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
    let v_bytes = variant_wasm("Bytes")?;
    let v_local_date = variant_wasm("LocalDate")?;
    let v_local_time = variant_wasm("LocalTime")?;
    let v_local_date_time = variant_wasm("LocalDateTime")?;
    let v_offset_date_time = variant_wasm("OffsetDateTime")?;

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
        v_bytes,
        v_local_date,
        v_local_time,
        v_local_date_time,
        v_offset_date_time,
    ]
    .into_iter()
    .map(|idx| ref_concrete(false, idx))
    .collect();
    let _ = (TY_ANY_ARR, ref_abstract(true, AbstractHeapType::Any));
    Some(types.alloc_fn_type(params, vec![]))
}
