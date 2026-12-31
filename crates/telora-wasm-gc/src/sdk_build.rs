//! Build a self-contained `sdk.wasm` artifact with stripped pure-interface headers (RFC 0326).
use crate::{
    artifact::{GcBundledData, GcPublication, attach_data, finish_publication},
    auto_impl::runner::{PluginLimits, PluginResolver, compile_stage0_plugin_with_limits},
    codegen::compile_sdk,
    sdk::{
        SDK_VERSION, SdkMetadata, SdkModuleIface, SdkOpKind, SdkRuntimeOp, SdkStage0Entry,
        SdkStage0Plugin, attach_sdk_sections,
    },
};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{
    AutoImplParamMode, AutoImplSite, AutoImplTraitSpec, AutoInherentTraitSpec, HirKind, Mir,
    ModuleId, ResolveState, Role, Stage0Target, StagedFnSpec, StagedRuntimeTarget, SymbolId,
    SymbolKind, TypeConstructor as T, TypeDefinition, TypeFnSpec, TypeId, TypeOperation,
    TypeSlotId, TypeState,
};
use telora_core::syntax::kinds::BindingKind;

pub struct SdkBuildOptions {
    pub crate_name: String,
    pub publication: GcPublication,
    pub bundled_data: Vec<GcBundledData>,
}

fn canonical_symbol(mir: &Mir, mut sym: SymbolId) -> SymbolId {
    for _ in 0..mir.symbols.len() {
        match mir.symbols[sym.index()].resolution {
            ResolveState::Bound(next) if next != sym => sym = next,
            _ => break,
        }
    }
    sym
}

fn slot_type_id(mir: &Mir, mut slot: TypeSlotId) -> Option<TypeId> {
    for _ in 0..mir.ty_slots.len() {
        match mir.ty_slots.get(slot.index())? {
            TypeState::Known(id) => return Some(*id),
            TypeState::ProxyTo(next) => slot = *next,
            _ => return None,
        }
    }
    None
}

fn is_service_collection_symbol(mir: &Mir, sym: SymbolId) -> bool {
    let sym = canonical_symbol(mir, sym);
    for &decl in &mir.symbols[sym.index()].declarations {
        for edge in &mir.hir[decl.index()].children {
            if edge.role != Role::Decorator {
                continue;
            }
            let Some(callee) = mir.hir[edge.node.index()]
                .children
                .iter()
                .find(|e| e.role == Role::Callee)
                .map(|e| e.node)
            else {
                continue;
            };
            let Some(res_slot) = mir.hir[callee.index()].resolution else {
                continue;
            };
            if let ResolveState::Bound(callee_sym) = mir.resolve_slots[res_slot.index()] {
                let target = canonical_symbol(mir, callee_sym);
                let def = &mir.symbols[target.index()];
                if def.name == "ServiceCollection"
                    && def.module.is_some_and(|m| {
                        mir.modules[m.index()]
                            .name
                            .starts_with("std/transform_service")
                    })
                {
                    return true;
                }
            }
        }
    }
    false
}

fn is_std_module(mod_name: &str) -> bool {
    mod_name == "std" || mod_name.starts_with("std/")
}

fn is_public_symbol_in_sdk(
    mir: &Mir,
    sym: SymbolId,
    sdk_modules: &BTreeSet<ModuleId>,
    exported_types: &BTreeSet<SymbolId>,
    exported_traits: &BTreeSet<SymbolId>,
    exported_abi_fns: &BTreeSet<SymbolId>,
) -> bool {
    let sym = canonical_symbol(mir, sym);
    if exported_types.contains(&sym)
        || exported_traits.contains(&sym)
        || exported_abi_fns.contains(&sym)
    {
        return true;
    }
    if let Some(m) = mir.symbols[sym.index()].module {
        if !sdk_modules.contains(&m) {
            // Builtin std/external types remain importable via their module path.
            return mir.exports[m.index()]
                .iter()
                .any(|&e| canonical_symbol(mir, e) == sym);
        }
    }
    false
}

struct IfaceEmitter<'a> {
    mir: &'a Mir,
    current_mod: ModuleId,
    current_crate: &'a str,
    is_primary_crate: bool,
    sdk_modules: &'a BTreeSet<ModuleId>,
    exported_types: &'a BTreeSet<SymbolId>,
    exported_traits: &'a BTreeSet<SymbolId>,
    exported_abi_fns: &'a BTreeSet<SymbolId>,
    type_defs_by_sym: &'a BTreeMap<SymbolId, &'a TypeDefinition>,
    next_alias_id: usize,
    imports: Vec<String>,
    imported_aliases: BTreeMap<SymbolId, String>,
    referenced_external: Vec<SymbolId>,
}

impl<'a> IfaceEmitter<'a> {
    fn import_alias(&mut self, sym: SymbolId) -> Result<String, String> {
        let sym = canonical_symbol(self.mir, sym);
        if let Some(existing) = self.imported_aliases.get(&sym) {
            return Ok(existing.clone());
        }
        let info = &self.mir.symbols[sym.index()];
        let Some(target_mod) = info.module else {
            return Err(format!(
                "SDK public type references built-in symbol `{}` without module origin",
                info.name
            ));
        };
        let mod_name = &self.mir.modules[target_mod.index()].name;
        if !self.sdk_modules.contains(&target_mod) && !is_std_module(mod_name) {
            self.referenced_external.push(sym);
        }
        if self.is_primary_crate
            && !is_public_symbol_in_sdk(
                self.mir,
                sym,
                self.sdk_modules,
                self.exported_types,
                self.exported_traits,
                self.exported_abi_fns,
            )
        {
            return Err(format!(
                "SDK public interface cannot reference private type `{}` from `{}`",
                info.name, mod_name
            ));
        }
        if info.module == Some(self.current_mod) {
            return Ok(info.name.clone());
        }
        if !self.is_primary_crate && self.sdk_modules.contains(&target_mod) {
            return Err(format!(
                "external dependency type in `{}` cannot reference primary SDK symbol `{}`",
                self.mir.modules[self.current_mod.index()].name,
                info.name
            ));
        }
        let mod_path = format_use_module_path(self.current_crate, mod_name);
        self.next_alias_id += 1;
        let alias = format!("__sdk_t{}", self.next_alias_id);
        self.imports
            .push(format!("use {mod_path}::{{ {} as {alias} }};", info.name));
        self.imported_aliases.insert(sym, alias.clone());
        Ok(alias)
    }

    fn render_type_id(&mut self, ty: TypeId) -> Result<String, String> {
        let resolved = &self.mir.types[ty.index()];
        Ok(match &resolved.constructor {
            T::Int => "Int".into(),
            T::Float => "Float".into(),
            T::String => "String".into(),
            T::Bytes => "Bytes".into(),
            T::Bool => "Bool".into(),
            T::Never => "Never".into(),
            T::Tuple if resolved.arguments.is_empty() => "Unit".into(),
            T::Tuple => {
                let parts = resolved
                    .arguments
                    .iter()
                    .map(|&a| self.render_type_id(a))
                    .collect::<Result<Vec<_>, _>>()?;
                if parts.len() == 1 {
                    format!("Tuple([{}])", parts[0])
                } else {
                    format!("({})", parts.join(", "))
                }
            }
            T::Array => format!("Array({})", self.render_type_id(resolved.arguments[0])?),
            T::Option => format!("Option({})", self.render_type_id(resolved.arguments[0])?),
            T::Result => format!(
                "Result({}, {})",
                self.render_type_id(resolved.arguments[0])?,
                self.render_type_id(resolved.arguments[1])?
            ),
            T::Dict => {
                let val_s = self.render_type_id(resolved.arguments[0])?;
                let key_ty = resolved.arguments[1];
                if self.mir.types[key_ty.index()].constructor == T::String {
                    format!("Dict({val_s})")
                } else {
                    let key_s = self.render_type_id(key_ty)?;
                    format!("Map({key_s}, {val_s})")
                }
            }
            T::Function => {
                let (ret, params) = resolved
                    .arguments
                    .split_last()
                    .ok_or("invalid Fn type in SDK header")?;
                let ps = params
                    .iter()
                    .map(|&p| self.render_type_id(p))
                    .collect::<Result<Vec<_>, _>>()?;
                format!("Fn({}) -> {}", ps.join(", "), self.render_type_id(*ret)?)
            }
            T::Parameter(p_sym) => self.mir.symbols[p_sym.index()].name.clone(),
            T::Nominal(sym) => {
                let sym = canonical_symbol(self.mir, *sym);
                let base = self.import_alias(sym)?;
                let arity = self
                    .type_defs_by_sym
                    .get(&sym)
                    .map(|d| d.parameters.len())
                    .unwrap_or(0);
                if arity == 0 {
                    base
                } else {
                    let args = resolved
                        .arguments
                        .iter()
                        .take(arity)
                        .map(|&a| self.render_type_id(a))
                        .collect::<Result<Vec<_>, _>>()?;
                    format!("{base}({})", args.join(", "))
                }
            }
            T::Record(fields) => {
                if fields.is_empty() {
                    "struct {}".into()
                } else {
                    let mut parts = Vec::with_capacity(fields.len());
                    for (name, &arg_ty) in fields.iter().zip(&resolved.arguments) {
                        parts.push(format!("{name}: {}", self.render_type_id(arg_ty)?));
                    }
                    format!("struct {{ {} }}", parts.join(", "))
                }
            }
            other => {
                return Err(format!("unsupported type constructor in SDK header: {other:?}"));
            }
        })
    }

    fn render_vocab(&mut self, vocab: &BTreeMap<String, SymbolId>) -> Result<String, String> {
        if vocab.is_empty() {
            return Ok(String::new());
        }
        let mut entries = Vec::with_capacity(vocab.len());
        for (alias, &sym) in vocab {
            let local_name = self.import_alias(sym)?;
            entries.push(format!("{alias}: {local_name}"));
        }
        Ok(format!(", {{ {} }}", entries.join(", ")))
    }
}

fn format_use_module_path(current_crate: &str, target_module: &str) -> String {
    let mut parts = target_module.split('/');
    let first = parts.next().unwrap_or("");
    let head = if first == current_crate {
        "crate"
    } else {
        first
    };
    let mut out = vec![head];
    out.extend(parts);
    out.join("::")
}

fn render_nominal_type_decl(
    mir: &Mir,
    emitter: &mut IfaceEmitter<'_>,
    canon: SymbolId,
    def: &TypeDefinition,
) -> Result<String, String> {
    let orig_name = &mir.symbols[canon.index()].name;
    let indexed_attr = if mir.indexed_types.contains_key(&canon) {
        "@__sdk_meta::indexed\n"
    } else {
        ""
    };
    let params_str = if def.parameters.is_empty() {
        String::new()
    } else {
        let ps = def
            .parameters
            .iter()
            .map(|&p| mir.symbols[p.index()].name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        format!("({ps})")
    };
    let body = match def.operation {
        TypeOperation::Newtype => {
            let member = def.members.first().ok_or("SDK newtype missing payload")?;
            let payload_slot = member.payload.ok_or("SDK newtype missing payload slot")?;
            let payload_ty =
                slot_type_id(mir, payload_slot).ok_or("SDK newtype payload type unresolved")?;
            let rendered = emitter.render_type_id(payload_ty)?;
            format!("struct({rendered})")
        }
        TypeOperation::Struct => {
            if def.members.is_empty() {
                "struct {}".into()
            } else {
                let mut fields = Vec::with_capacity(def.members.len());
                for m in &def.members {
                    let fslot = m.payload.ok_or("SDK struct field missing payload")?;
                    let fty =
                        slot_type_id(mir, fslot).ok_or("SDK struct field type unresolved")?;
                    let rendered = emitter.render_type_id(fty)?;
                    fields.push(format!("    {}: {rendered},", m.name));
                }
                format!("struct {{\n{}\n}}", fields.join("\n"))
            }
        }
        TypeOperation::Enum => {
            let mut variants = Vec::with_capacity(def.members.len());
            for m in &def.members {
                if let Some(vslot) = m.payload {
                    let vty =
                        slot_type_id(mir, vslot).ok_or("SDK enum variant type unresolved")?;
                    let rendered = emitter.render_type_id(vty)?;
                    variants.push(format!("    {}({rendered}),", m.name));
                } else {
                    variants.push(format!("    {},", m.name));
                }
            }
            format!("enum {{\n{}\n}}", variants.join("\n"))
        }
        other => {
            return Err(format!(
                "unsupported type operation {other:?} in SDK header for `{orig_name}`"
            ));
        }
    };
    Ok(format!("{indexed_attr}pub type {orig_name}{params_str} = {body};"))
}

fn render_trait_decl(
    mir: &Mir,
    emitter: &mut IfaceEmitter<'_>,
    canon: SymbolId,
    type_defs_by_sym: &BTreeMap<SymbolId, &TypeDefinition>,
    auto_inherent_by_trait: &BTreeMap<SymbolId, &AutoInherentTraitSpec>,
    auto_impl_by_trait: &BTreeMap<SymbolId, &AutoImplTraitSpec>,
) -> Result<String, String> {
    let orig_name = &mir.symbols[canon.index()].name;
    let mut header_attrs = Vec::new();
    let mut param_mode: Option<&AutoImplParamMode> = None;
    if let Some(spec) = auto_inherent_by_trait.get(&canon) {
        header_attrs.push(format!("@__sdk_meta::auto_inherent({:?})", spec.plugin_entry));
        param_mode = Some(&spec.param_mode);
    }
    if let Some(spec) = auto_impl_by_trait.get(&canon) {
        header_attrs.push(format!("@__sdk_meta::auto_impl({:?})", spec.plugin_entry));
        if param_mode.is_none() || spec.param_mode != AutoImplParamMode::Inherit {
            param_mode = Some(&spec.param_mode);
        }
    }
    match param_mode {
        Some(AutoImplParamMode::None) => {
            header_attrs.push("@__sdk_meta::auto_impl_params(__sdk_meta::ParamMode::None)".into());
        }
        Some(AutoImplParamMode::All(traits)) => {
            let mut rendered = Vec::with_capacity(traits.len());
            for &t in traits {
                rendered.push(emitter.import_alias(t)?);
            }
            header_attrs.push(format!(
                "@__sdk_meta::auto_impl_params(__sdk_meta::ParamMode::All([{}]))",
                rendered.join(", ")
            ));
        }
        _ => {}
    }

    let mut body_lines = Vec::new();
    if let Some(&decl_node) = mir.symbols[canon.index()].declarations.last() {
        for edge in &mir.hir[decl_node.index()].children {
            if edge.role != Role::Attribute {
                continue;
            }
            let attr_node = edge.node;
            let HirKind::TraitAttribute { name, nullary } = &mir.hir[attr_node.index()].kind
            else {
                continue;
            };
            let site = mir
                .auto_impl_attrs
                .iter()
                .find(|a| canonical_symbol(mir, a.trait_symbol) == canon && a.attr_name == *name)
                .map(|a| match a.site {
                    AutoImplSite::Type => "Type",
                    AutoImplSite::Field => "Field",
                    AutoImplSite::Variant => "Variant",
                })
                .ok_or_else(|| {
                    format!("SDK trait `{orig_name}` attribute `{name}` missing @meta::attr site")
                })?;
            if *nullary {
                body_lines.push(format!(
                    "    @__sdk_meta::attr(__sdk_meta::TargetSite::{site}) decl {name};"
                ));
            } else {
                let ann = mir.hir[attr_node.index()]
                    .children
                    .iter()
                    .find(|e| e.role == Role::Annotation)
                    .map(|e| e.node)
                    .ok_or_else(|| {
                        format!(
                            "SDK trait `{orig_name}` attribute `{name}` missing contract annotation"
                        )
                    })?;
                let raw_ty = slot_type_id(mir, ann.ty()).ok_or_else(|| {
                    format!("SDK trait `{orig_name}` attribute `{name}` contract unresolved")
                })?;
                let inner_ty = if mir.types[raw_ty.index()].constructor == T::Meta
                    && mir.types[raw_ty.index()].arguments.len() == 1
                {
                    mir.types[raw_ty.index()].arguments[0]
                } else {
                    raw_ty
                };
                let rendered = emitter.render_type_id(inner_ty)?;
                body_lines.push(format!(
                    "    @__sdk_meta::attr(__sdk_meta::TargetSite::{site}) decl {name}: {rendered};"
                ));
            }
        }
    }

    if let Some(def) = type_defs_by_sym.get(&canon) {
        for m in &def.members {
            let mslot = m
                .payload
                .ok_or_else(|| format!("SDK trait `{orig_name}` member `{}` missing type", m.name))?;
            let mty = slot_type_id(mir, mslot).ok_or_else(|| {
                format!("SDK trait `{orig_name}` member `{}` type unresolved", m.name)
            })?;
            let rendered = emitter.render_type_id(mty)?;
            body_lines.push(format!("    decl {}: {rendered};", m.name));
        }
    }

    let prefix = if header_attrs.is_empty() {
        String::new()
    } else {
        format!("{}\n", header_attrs.join("\n"))
    };
    if body_lines.is_empty() {
        Ok(format!("{prefix}pub trait {orig_name} {{}};"))
    } else {
        Ok(format!(
            "{prefix}pub trait {orig_name} {{\n{}\n}};",
            body_lines.join("\n")
        ))
    }
}

fn assemble_iface_source(
    child_mods: &[String],
    imports: &[String],
    decl_blocks: &[String],
    reexports: &[String],
    needs_meta_import: bool,
) -> String {
    let mut source_parts = Vec::new();
    if !child_mods.is_empty() {
        source_parts.push(child_mods.join("\n"));
    }
    if needs_meta_import {
        source_parts.push("use std::meta as __sdk_meta;".to_owned());
    }
    if !imports.is_empty() {
        source_parts.push(imports.join("\n"));
    }
    if !decl_blocks.is_empty() {
        source_parts.push(decl_blocks.join("\n\n"));
    }
    if !reexports.is_empty() {
        source_parts.push(reexports.join("\n"));
    }
    if source_parts.is_empty() {
        String::new()
    } else {
        source_parts.join("\n\n") + "\n"
    }
}

pub fn build_sdk_artifact(
    mir: &Mir,
    resolver: &PluginResolver<'_>,
    opts: SdkBuildOptions,
) -> Result<Vec<u8>, String> {
    let provided = opts.bundled_data.clone();
    build_sdk_artifact_with_data_loader(mir, resolver, opts, |name| {
        provided
            .iter()
            .find(|d| d.name == name)
            .map(|d| (d.format, d.bytes.clone()))
            .ok_or_else(|| format!("missing bundled SDK data module {name:?}"))
    })
}

pub fn build_sdk_artifact_with_data_loader(
    mir: &Mir,
    resolver: &PluginResolver<'_>,
    opts: SdkBuildOptions,
    load_data: impl FnMut(&str) -> Result<(crate::artifact::GcDataFormat, Vec<u8>), String>,
) -> Result<Vec<u8>, String> {
    build_sdk_artifact_with_data_loader_and_limits(
        mir,
        resolver,
        opts,
        PluginLimits::default(),
        load_data,
    )
}

pub fn build_sdk_artifact_with_data_loader_and_limits(
    mir: &Mir,
    resolver: &PluginResolver<'_>,
    opts: SdkBuildOptions,
    plugin_limits: PluginLimits,
    mut load_data: impl FnMut(&str) -> Result<(crate::artifact::GcDataFormat, Vec<u8>), String>,
) -> Result<Vec<u8>, String> {
    let prefix = format!("{}/", opts.crate_name);
    let mut sdk_module_ids = Vec::new();
    let mut sdk_module_set = BTreeSet::new();
    for (idx, m) in mir.modules.iter().enumerate() {
        if m.name == opts.crate_name || m.name.starts_with(&prefix) {
            let id = ModuleId::from_index(idx);
            sdk_module_ids.push(id);
            sdk_module_set.insert(id);
        }
    }
    if sdk_module_ids.is_empty() {
        return Err(format!("SDK crate {:?} has no modules in MIR", opts.crate_name));
    }

    let type_fns_by_sym: BTreeMap<SymbolId, &TypeFnSpec> = mir
        .type_fns
        .iter()
        .map(|s| (canonical_symbol(mir, s.symbol), s))
        .collect();
    let staged_fns_by_sym: BTreeMap<SymbolId, &StagedFnSpec> = mir
        .staged_fns
        .iter()
        .map(|s| (canonical_symbol(mir, s.symbol), s))
        .collect();
    let type_defs_by_sym: BTreeMap<SymbolId, &TypeDefinition> = mir
        .type_definitions
        .iter()
        .map(|d| (canonical_symbol(mir, d.symbol), d))
        .collect();
    let auto_inherent_by_trait: BTreeMap<SymbolId, &AutoInherentTraitSpec> = mir
        .auto_inherent_traits
        .iter()
        .map(|s| (canonical_symbol(mir, s.trait_symbol), s))
        .collect();
    let auto_impl_by_trait: BTreeMap<SymbolId, &AutoImplTraitSpec> = mir
        .auto_impl_traits
        .iter()
        .map(|s| (canonical_symbol(mir, s.trait_symbol), s))
        .collect();

    // Collect all public exported types, traits, type_fn, staged_fn, and abi_export symbols.
    let mut exported_types = BTreeSet::new();
    let mut exported_traits = BTreeSet::new();
    let mut exported_abi_fns = BTreeSet::new();
    for &mod_id in &sdk_module_ids {
        for &exp in &mir.exports[mod_id.index()] {
            let canon = canonical_symbol(mir, exp);
            match mir.symbols[canon.index()].kind {
                SymbolKind::Declaration(BindingKind::Type | BindingKind::NativeType)
                    if !is_service_collection_symbol(mir, canon) =>
                {
                    exported_types.insert(canon);
                }
                SymbolKind::Declaration(BindingKind::Trait) => {
                    exported_traits.insert(canon);
                }
                _ => {}
            }
        }
    }

    // Collect exported @meta::staged_fn ops, @meta::abi_export functions/methods,
    // and all Stage 0 targets (external plugin crates or in-SDK Stage 0 functions).
    let mut runtime_ops: Vec<SdkRuntimeOp> = Vec::new();
    let mut runtime_ops_codegen: Vec<(SymbolId, SdkOpKind)> = Vec::new();
    let mut seen_op_names: BTreeSet<String> = BTreeSet::new();
    let mut op_names_by_staged_sym: BTreeMap<SymbolId, String> = BTreeMap::new();
    let mut abi_op_by_sym: BTreeMap<SymbolId, String> = BTreeMap::new();
    let mut inherent_abi_by_mod_target: BTreeMap<(ModuleId, SymbolId), Vec<(SymbolId, String, String)>> =
        BTreeMap::new();
    let mut plugin_entries: BTreeMap<String, String> = BTreeMap::new();
    let mut stage0_symbols: Vec<SymbolId> = Vec::new();
    let mut stage0_entry_stubs: Vec<(String, String, String, SymbolId)> = Vec::new();
    let mut stage0_entry_by_sym: BTreeMap<SymbolId, String> = BTreeMap::new();

    for &mod_id in &sdk_module_ids {
        let mod_name = &mir.modules[mod_id.index()].name;
        for &exp in &mir.exports[mod_id.index()] {
            let canon = canonical_symbol(mir, exp);
            if mir.symbols[canon.index()].module != Some(mod_id) {
                continue;
            }
            let canon_name = mir.symbols[canon.index()].name.clone();
            if let Some(ai_spec) = auto_inherent_by_trait.get(&canon) {
                let decl_crate = mir.modules[mir.hir[ai_spec.spec_node.index()].module.index()]
                    .name
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_owned();
                plugin_entries
                    .entry(ai_spec.plugin_entry.clone())
                    .or_insert(decl_crate);
            }
            if let Some(ai_spec) = auto_impl_by_trait.get(&canon) {
                let decl_crate = mir.modules[mir.hir[ai_spec.spec_node.index()].module.index()]
                    .name
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_owned();
                plugin_entries
                    .entry(ai_spec.plugin_entry.clone())
                    .or_insert(decl_crate);
            }
            if let Some(tf_spec) = type_fns_by_sym.get(&canon) {
                match &tf_spec.stage0_target {
                    Stage0Target::ExternalPlugin(entry) => {
                        let decl_crate = mir.modules[tf_spec.declaring_module.index()]
                            .name
                            .split('/')
                            .next()
                            .unwrap_or("")
                            .to_owned();
                        plugin_entries.entry(entry.clone()).or_insert(decl_crate);
                    }
                    Stage0Target::Local(s0_sym) => {
                        if !stage0_entry_by_sym.contains_key(&canon) {
                            let entry_name = format!("{mod_name}:{canon_name}");
                            stage0_entry_by_sym.insert(canon, entry_name.clone());
                            stage0_symbols.push(*s0_sym);
                            stage0_entry_stubs.push((
                                entry_name,
                                mod_name.clone(),
                                canon_name.clone(),
                                *s0_sym,
                            ));
                        }
                    }
                    Stage0Target::SdkEntry(_) => {
                        return Err(format!(
                            "SDK build cannot re-export external sdk_stage0 `{canon_name}`"
                        ));
                    }
                }
            }
            if let Some(sf_spec) = staged_fns_by_sym.get(&canon) {
                let StagedRuntimeTarget::Local(rt_sym) = sf_spec.runtime_target else {
                    return Err(format!(
                        "SDK build cannot export staged_fn `{canon_name}` with external runtime target"
                    ));
                };
                let op_name = format!("{mod_name}:{canon_name}");
                if !op_names_by_staged_sym.contains_key(&canon) {
                    if !seen_op_names.insert(op_name.clone()) {
                        return Err(format!("duplicate SDK runtime op name `{op_name}`"));
                    }
                    op_names_by_staged_sym.insert(canon, op_name.clone());
                    runtime_ops.push(SdkRuntimeOp {
                        op_name: op_name.clone(),
                        module: mod_name.clone(),
                        export_name: canon_name.clone(),
                        kind: SdkOpKind::StagedFn,
                    });
                    runtime_ops_codegen.push((rt_sym, SdkOpKind::StagedFn));
                }
                match &sf_spec.stage0_target {
                    Stage0Target::ExternalPlugin(entry) => {
                        let decl_crate = mir.modules[sf_spec.declaring_module.index()]
                            .name
                            .split('/')
                            .next()
                            .unwrap_or("")
                            .to_owned();
                        plugin_entries.entry(entry.clone()).or_insert(decl_crate);
                    }
                    Stage0Target::Local(s0_sym) => {
                        if !stage0_entry_by_sym.contains_key(&canon) {
                            stage0_entry_by_sym.insert(canon, op_name.clone());
                            stage0_symbols.push(*s0_sym);
                            stage0_entry_stubs.push((
                                op_name,
                                mod_name.clone(),
                                canon_name,
                                *s0_sym,
                            ));
                        }
                    }
                    Stage0Target::SdkEntry(_) => {
                        return Err(format!(
                            "SDK build cannot re-export external sdk_stage0 `{canon_name}`"
                        ));
                    }
                }
            }
        }
    }

    // Collect @meta::abi_export top-level defs and inherent impl methods inside SDK modules.
    for record in &mir.abi_exports {
        let canon = canonical_symbol(mir, record.symbol);
        let mod_id = mir.hir[record.binding_node.index()].module;
        if !sdk_module_set.contains(&mod_id) {
            continue;
        }
        let mod_name = &mir.modules[mod_id.index()].name;
        if let Some(target_sym) = record.inherent_target {
            let target_canon = canonical_symbol(mir, target_sym);
            if !exported_types.contains(&target_canon) {
                return Err(format!(
                    "SDK @meta::abi_export inherent method `{}` targets non-exported type `{}`",
                    record.member_name, mir.symbols[target_canon.index()].name
                ));
            }
            let target_name = &mir.symbols[target_canon.index()].name;
            let op_name = format!("{mod_name}:{target_name}::{}", record.member_name);
            if !seen_op_names.insert(op_name.clone()) {
                return Err(format!("duplicate SDK runtime op name `{op_name}`"));
            }
            runtime_ops.push(SdkRuntimeOp {
                op_name: op_name.clone(),
                module: mod_name.clone(),
                export_name: format!("{target_name}::{}", record.member_name),
                kind: SdkOpKind::AbiExport,
            });
            runtime_ops_codegen.push((canon, SdkOpKind::AbiExport));
            abi_op_by_sym.insert(canon, op_name.clone());
            inherent_abi_by_mod_target
                .entry((mod_id, target_canon))
                .or_default()
                .push((canon, record.member_name.clone(), op_name));
        } else {
            let is_mod_exported = mir.exports[mod_id.index()]
                .iter()
                .any(|&e| canonical_symbol(mir, e) == canon);
            if !is_mod_exported {
                continue;
            }
            let op_name = format!("{mod_name}:{}", record.member_name);
            if !seen_op_names.insert(op_name.clone()) {
                return Err(format!("duplicate SDK runtime op name `{op_name}`"));
            }
            runtime_ops.push(SdkRuntimeOp {
                op_name: op_name.clone(),
                module: mod_name.clone(),
                export_name: record.member_name.clone(),
                kind: SdkOpKind::AbiExport,
            });
            runtime_ops_codegen.push((canon, SdkOpKind::AbiExport));
            abi_op_by_sym.insert(canon, op_name);
            exported_abi_fns.insert(canon);
        }
    }

    // Compile all Stage 0 plugins once into WasmGC bytecode for bundling.
    let mut stage0_wasms = BTreeMap::new();
    let mut stage0_plugins = Vec::with_capacity(plugin_entries.len());
    for (entry, decl_crate) in plugin_entries {
        let compiled =
            compile_stage0_plugin_with_limits(&decl_crate, &entry, resolver, plugin_limits)?;
        stage0_plugins.push(SdkStage0Plugin {
            entry: entry.clone(),
            sha256: compiled.sha256.clone(),
        });
        stage0_wasms.insert(entry, compiled.compiled.wasm_bytes.clone());
    }

    // Synthesize pure-interface header files from MIR public exports (zero upstream source / fn bodies).
    let mut iface_modules = Vec::with_capacity(sdk_module_ids.len());
    let mut pending_external: Vec<SymbolId> = Vec::new();
    for &mod_id in &sdk_module_ids {
        let mod_name = &mir.modules[mod_id.index()].name;
        let mut child_mods = Vec::new();
        let mut decl_blocks = Vec::new();
        let mut reexports = Vec::new();

        let mut emitter = IfaceEmitter {
            mir,
            current_mod: mod_id,
            current_crate: &opts.crate_name,
            is_primary_crate: true,
            sdk_modules: &sdk_module_set,
            exported_types: &exported_types,
            exported_traits: &exported_traits,
            exported_abi_fns: &exported_abi_fns,
            type_defs_by_sym: &type_defs_by_sym,
            next_alias_id: 0,
            imports: Vec::new(),
            imported_aliases: BTreeMap::new(),
            referenced_external: Vec::new(),
        };

        let mut seen_defined = BTreeSet::new();
        for &exp in &mir.exports[mod_id.index()] {
            let exp_name = &mir.symbols[exp.index()].name;
            let canon = canonical_symbol(mir, exp);
            if let SymbolKind::Namespace(child_id) = mir.symbols[canon.index()].kind {
                let expected = format!("{mod_name}/{exp_name}");
                if mir.modules[child_id.index()].name == expected && sdk_module_set.contains(&child_id)
                {
                    child_mods.push(format!("pub mod {exp_name};"));
                }
                continue;
            }
            if is_service_collection_symbol(mir, canon) {
                continue;
            }
            let sym_kind = mir.symbols[canon.index()].kind;
            let is_abi_def = matches!(sym_kind, SymbolKind::Declaration(BindingKind::Def))
                && abi_op_by_sym.contains_key(&canon);
            let is_trait = matches!(sym_kind, SymbolKind::Declaration(BindingKind::Trait));
            if !matches!(
                sym_kind,
                SymbolKind::Declaration(BindingKind::Type | BindingKind::NativeType)
            ) && !is_abi_def
                && !is_trait
            {
                continue;
            }
            let defined_here = mir.symbols[canon.index()].module == Some(mod_id);
            if defined_here && seen_defined.insert(canon) {
                let orig_name = &mir.symbols[canon.index()].name;
                if is_abi_def {
                    let op_name = &abi_op_by_sym[&canon];
                    let fn_ty = slot_type_id(mir, mir.symbol_types[canon.index()])
                        .ok_or_else(|| format!("SDK @meta::abi_export `{orig_name}` type unresolved"))?;
                    let sig = emitter.render_type_id(fn_ty)?;
                    let sdk_target = format!("sdk:{op_name}");
                    decl_blocks.push(format!(
                        "@__sdk_meta::abi_import({sdk_target:?})\npub def {orig_name}: {sig} = panic!(\"abi_import stub\");"
                    ));
                } else if is_trait {
                    decl_blocks.push(render_trait_decl(
                        mir,
                        &mut emitter,
                        canon,
                        &type_defs_by_sym,
                        &auto_inherent_by_trait,
                        &auto_impl_by_trait,
                    )?);
                } else if let Some(tf_spec) = type_fns_by_sym.get(&canon) {
                    let stage0_arg = match &tf_spec.stage0_target {
                        Stage0Target::ExternalPlugin(entry) => entry.clone(),
                        Stage0Target::Local(_) => {
                            let entry_name = stage0_entry_by_sym
                                .get(&canon)
                                .ok_or("missing assigned SDK stage0 entry")?;
                            format!("sdk_stage0:{entry_name}")
                        }
                        Stage0Target::SdkEntry(_) => {
                            return Err(format!(
                                "SDK build cannot re-export external sdk_stage0 `{orig_name}`"
                            ));
                        }
                    };
                    let vocab_suffix = emitter.render_vocab(&tf_spec.vocab)?;
                    let params = (0..tf_spec.param_count)
                        .map(|i| format!("P{i}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let params_str = if tf_spec.param_count == 0 {
                        String::new()
                    } else {
                        format!("({params})")
                    };
                    decl_blocks.push(format!(
                        "@__sdk_meta::type_fn({stage0_arg:?}{vocab_suffix})\npub type {orig_name}{params_str} = __sdk_meta::TypeFn;",
                    ));
                } else if let Some(sf_spec) = staged_fns_by_sym.get(&canon) {
                    let stage0_arg = match &sf_spec.stage0_target {
                        Stage0Target::ExternalPlugin(entry) => entry.clone(),
                        Stage0Target::Local(_) => {
                            let entry_name = stage0_entry_by_sym
                                .get(&canon)
                                .ok_or("missing assigned SDK stage0 entry")?;
                            format!("sdk_stage0:{entry_name}")
                        }
                        Stage0Target::SdkEntry(_) => {
                            return Err(format!(
                                "SDK build cannot re-export external sdk_stage0 `{orig_name}`"
                            ));
                        }
                    };
                    let op_name = op_names_by_staged_sym
                        .get(&canon)
                        .ok_or("missing assigned SDK runtime op")?;
                    let vocab_suffix = emitter.render_vocab(&sf_spec.vocab)?;
                    let sdk_target = format!("sdk:{op_name}");
                    decl_blocks.push(format!(
                        "@__sdk_meta::staged_fn({stage0_arg:?}, {sdk_target:?}{vocab_suffix})\npub type {orig_name} = __sdk_meta::StagedFn;",
                    ));
                } else if let Some(def) = type_defs_by_sym.get(&canon) {
                    decl_blocks.push(render_nominal_type_decl(mir, &mut emitter, canon, def)?);
                }
                if exp_name != orig_name {
                    reexports.push(format!("pub use self::{{ {orig_name} as {exp_name} }};"));
                }
            } else if !defined_here {
                let target_alias = emitter.import_alias(canon)?;
                if exp_name == &target_alias {
                    reexports.push(format!("pub use self::{{ {target_alias} }};"));
                } else {
                    reexports.push(format!(
                        "pub use self::{{ {target_alias} as {exp_name} }};"
                    ));
                }
            }
        }

        for (&(m_id, target_sym), methods) in &inherent_abi_by_mod_target {
            if m_id != mod_id {
                continue;
            }
            let target_ref = emitter.import_alias(target_sym)?;
            let mut method_blocks = Vec::with_capacity(methods.len());
            for (method_sym, member_name, op_name) in methods {
                let fn_ty = slot_type_id(mir, mir.symbol_types[method_sym.index()]).ok_or_else(
                    || {
                        format!(
                            "SDK @meta::abi_export inherent method `{member_name}` type unresolved"
                        )
                    },
                )?;
                let sig = emitter.render_type_id(fn_ty)?;
                let sdk_target = format!("sdk:{op_name}");
                method_blocks.push(format!(
                    "    @__sdk_meta::abi_import({sdk_target:?})\n    pub def {member_name}: {sig} = panic!(\"abi_import stub\");"
                ));
            }
            decl_blocks.push(format!(
                "impl {target_ref} {{\n{}\n}};",
                method_blocks.join("\n")
            ));
        }

        let needs_meta = decl_blocks.iter().any(|b| b.contains("__sdk_meta::"));
        iface_modules.push(SdkModuleIface {
            name: mod_name.clone(),
            source: assemble_iface_source(
                &child_mods,
                &emitter.imports,
                &decl_blocks,
                &reexports,
                needs_meta,
            ),
        });
        pending_external.extend(emitter.referenced_external);
    }

    // Statically link referenced non-std dependency crate public type skeletons into telora.sdk.meta.
    let mut seen_external: BTreeSet<SymbolId> = BTreeSet::new();
    let mut dep_types_by_mod: BTreeMap<ModuleId, BTreeSet<SymbolId>> = BTreeMap::new();
    while let Some(sym) = pending_external.pop() {
        let canon = canonical_symbol(mir, sym);
        if !seen_external.insert(canon) {
            continue;
        }
        let info = &mir.symbols[canon.index()];
        let Some(target_mod) = info.module else {
            continue;
        };
        let mod_name = &mir.modules[target_mod.index()].name;
        if sdk_module_set.contains(&target_mod) || is_std_module(mod_name) {
            continue;
        }
        let Some(def) = type_defs_by_sym.get(&canon) else {
            return Err(format!(
                "SDK build cannot statically link non-nominal external symbol `{}` from `{mod_name}`",
                info.name
            ));
        };
        dep_types_by_mod.entry(target_mod).or_default().insert(canon);
        let ext_crate = mod_name.split('/').next().unwrap_or("");
        let mut dry = IfaceEmitter {
            mir,
            current_mod: target_mod,
            current_crate: ext_crate,
            is_primary_crate: false,
            sdk_modules: &sdk_module_set,
            exported_types: &exported_types,
            exported_traits: &exported_traits,
            exported_abi_fns: &exported_abi_fns,
            type_defs_by_sym: &type_defs_by_sym,
            next_alias_id: 0,
            imports: Vec::new(),
            imported_aliases: BTreeMap::new(),
            referenced_external: Vec::new(),
        };
        let _ = render_nominal_type_decl(mir, &mut dry, canon, def)?;
        pending_external.extend(dry.referenced_external);
    }

    if !dep_types_by_mod.is_empty() {
        let mut mod_name_to_id: BTreeMap<String, ModuleId> = BTreeMap::new();
        let mut all_ext_mod_names: BTreeSet<String> = BTreeSet::new();
        let mut ext_children: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for &mod_id in dep_types_by_mod.keys() {
            let full = mir.modules[mod_id.index()].name.clone();
            mod_name_to_id.insert(full.clone(), mod_id);
            all_ext_mod_names.insert(full.clone());
            let mut cur = full.as_str();
            while let Some((parent, child)) = cur.rsplit_once('/') {
                all_ext_mod_names.insert(parent.to_owned());
                ext_children
                    .entry(parent.to_owned())
                    .or_default()
                    .insert(child.to_owned());
                cur = parent;
            }
        }
        for ext_mod_name in all_ext_mod_names {
            let child_mods: Vec<String> = ext_children
                .get(&ext_mod_name)
                .map(|cs| cs.iter().map(|c| format!("pub mod {c};")).collect())
                .unwrap_or_default();
            let mut decl_blocks = Vec::new();
            let mut imports = Vec::new();
            if let Some(&mod_id) = mod_name_to_id.get(&ext_mod_name) {
                let ext_crate = ext_mod_name.split('/').next().unwrap_or("");
                let mut emitter = IfaceEmitter {
                    mir,
                    current_mod: mod_id,
                    current_crate: ext_crate,
                    is_primary_crate: false,
                    sdk_modules: &sdk_module_set,
                    exported_types: &exported_types,
                    exported_traits: &exported_traits,
                    exported_abi_fns: &exported_abi_fns,
                    type_defs_by_sym: &type_defs_by_sym,
                    next_alias_id: 0,
                    imports: Vec::new(),
                    imported_aliases: BTreeMap::new(),
                    referenced_external: Vec::new(),
                };
                for &canon in &dep_types_by_mod[&mod_id] {
                    decl_blocks.push(render_nominal_type_decl(
                        mir,
                        &mut emitter,
                        canon,
                        type_defs_by_sym[&canon],
                    )?);
                }
                imports = emitter.imports;
            }
            let needs_meta = decl_blocks.iter().any(|b| b.contains("__sdk_meta::"));
            iface_modules.push(SdkModuleIface {
                name: ext_mod_name,
                source: assemble_iface_source(&child_mods, &imports, &decl_blocks, &[], needs_meta),
            });
        }
    }

    let mut all_sdk_roots = Vec::with_capacity(runtime_ops_codegen.len() + stage0_symbols.len());
    let mut seen_roots = BTreeSet::new();
    for &(sym, _) in &runtime_ops_codegen {
        if seen_roots.insert(sym) {
            all_sdk_roots.push(sym);
        }
    }
    for &sym in &stage0_symbols {
        if seen_roots.insert(sym) {
            all_sdk_roots.push(sym);
        }
    }
    if all_sdk_roots.is_empty() && !stage0_plugins.is_empty() {
        let meta_mod_idx = mir
            .modules
            .iter()
            .position(|m| m.name == "std/meta")
            .ok_or("pure Stage 0 plugin SDK build requires std/meta module")?;
        let dummy_sym = mir.exports[meta_mod_idx]
            .iter()
            .copied()
            .map(|s| canonical_symbol(mir, s))
            .find(|&s| mir.symbols[s.index()].name == "abi_export")
            .ok_or("pure Stage 0 plugin SDK build requires std/meta::abi_export symbol")?;
        all_sdk_roots.push(dummy_sym);
    }

    let sealed = mir.seal().map_err(|ds| {
        ds.iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let executable = sealed.seal_sdk_roots(&all_sdk_roots).map_err(|ds| {
        ds.iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let compiled = compile_sdk(&executable, &runtime_ops_codegen, &stage0_symbols)?;
    let mut stage0_entries = Vec::with_capacity(stage0_entry_stubs.len());
    for (entry_name, module, export_name, s0_sym) in stage0_entry_stubs {
        let fn_ty = slot_type_id(mir, mir.symbol_types[s0_sym.index()])
            .ok_or_else(|| format!("SDK stage0 entry `{entry_name}` type unresolved"))?;
        let fn_info = compiled
            .manifest
            .types
            .get(fn_ty.index())
            .ok_or_else(|| format!("SDK stage0 entry `{entry_name}` missing from manifest"))?;
        let arg_type = *fn_info
            .fn_params
            .first()
            .ok_or_else(|| format!("SDK stage0 entry `{entry_name}` missing parameter type"))?;
        let ret_type = fn_info
            .fn_ret
            .ok_or_else(|| format!("SDK stage0 entry `{entry_name}` missing return type"))?;
        stage0_entries.push(SdkStage0Entry {
            entry_name,
            module,
            export_name,
            arg_type,
            ret_type,
        });
    }
    let mut bundled = Vec::with_capacity(compiled.manifest.data_modules.len());
    for data in &compiled.manifest.data_modules {
        let (format, bytes) = load_data(&data.name)?;
        bundled.push(GcBundledData {
            symbol: data.symbol,
            name: data.name.clone(),
            format,
            bytes,
        });
    }
    let with_data = attach_data(&compiled.wasm_bytes, &bundled)?;
    let published = finish_publication(&with_data, &opts.publication)?;
    let meta = SdkMetadata {
        version: SDK_VERSION,
        crate_name: opts.crate_name,
        modules: iface_modules,
        runtime_ops,
        stage0_plugins,
        stage0_entries,
    };
    attach_sdk_sections(&published, &meta, &stage0_wasms)
}
