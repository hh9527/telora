//! Telora JS backend: compiles `SealedExecutable` into an ES Module (`createModule(ctx)`).
mod emit;
mod emit_codec;
mod emit_natives;
mod emit_pat;
mod layout;
mod plan;
mod runtime;

#[cfg(test)]
mod tests;

use crate::{emit::Emitter, layout::JsTypeRegistry, plan::JsPlan, runtime::RUNTIME_PREAMBLE};
use telora_core::mir::{SealedExecutable, TypeConstructor as T};

#[derive(Clone, Debug)]
pub struct CompiledJsModule {
    pub source: String,
    pub export_name: String,
    pub is_function: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledJsExport {
    pub name: String,
    pub is_function: bool,
}

#[derive(Clone, Debug)]
pub struct CompiledJsBundle {
    pub source: String,
    pub exports: Vec<CompiledJsExport>,
}

pub fn compile_export(executable: &SealedExecutable<'_>) -> Result<CompiledJsModule, String> {
    let mir = executable.sealed_mir().mir();
    let export_name = mir
        .hir_symbols
        .get(executable.root().index())
        .and_then(|s| *s)
        .map(|sym| mir.symbols[sym.index()].name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "main".into());
    compile_export_named(executable, &export_name)
}

pub fn compile_export_named(
    executable: &SealedExecutable<'_>,
    export_name: &str,
) -> Result<CompiledJsModule, String> {
    let bundle = compile_exports(&[(export_name, executable)])?;
    let is_function = bundle.exports[0].is_function;
    Ok(CompiledJsModule {
        source: bundle.source,
        export_name: export_name.to_owned(),
        is_function,
    })
}

pub fn compile_exports(
    exports: &[(&str, &SealedExecutable<'_>)],
) -> Result<CompiledJsBundle, String> {
    if exports.is_empty() {
        return Err("telora-js: expected at least one export".into());
    }
    let mir = exports[0].1.sealed_mir().mir();
    let layout = JsTypeRegistry::build(mir)?;
    let plan = JsPlan::from_exports(exports)?;
    let mut emitter = Emitter::new(mir, &plan, &layout);
    let root_fns = emitter.emit_exports()?;

    let mut export_meta = Vec::with_capacity(plan.roots.len());
    let mut return_entries = Vec::with_capacity(plan.roots.len());
    for ((name, root_key), (_, root_fn)) in plan.roots.iter().zip(root_fns.iter()) {
        let root_ty = root_key.effective_ty(mir, root_key.node)?;
        export_meta.push(CompiledJsExport {
            name: name.clone(),
            is_function: mir.types[root_ty.index()].constructor == T::Function,
        });
        let name_lit = serde_json::to_string(name).unwrap();
        return_entries.push(format!("[{name_lit}]: {root_fn}()"));
    }

    let mut sections = Vec::new();
    sections.push(RUNTIME_PREAMBLE.trim().to_string());
    if !emitter.extra_fns.is_empty() {
        sections.push(emitter.extra_fns.join("\n"));
    }
    if !emitter.demands.is_empty() {
        sections.push(emitter.demands.join("\n"));
    }
    sections.push(format!("return {{ {} }};", return_entries.join(", ")));

    let body = sections
        .join("\n\n")
        .lines()
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("  {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let source = format!(
        "export function createModule(ctx = {{}}) {{\n{body}\n}}\nexport default createModule;\n"
    );

    Ok(CompiledJsBundle {
        source,
        exports: export_meta,
    })
}
