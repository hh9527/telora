//! Telora JS backend: compiles `SealedExecutable` into an ES Module (`createModule(ctx)`).
mod emit;
mod emit_codec;
mod emit_natives;
mod emit_parse;
mod emit_pat;
mod emit_quote;
mod layout;
mod plan;
mod runtime;
mod sourcemap;

#[cfg(test)]
mod tests;

use crate::{
    emit::Emitter,
    layout::JsTypeRegistry,
    plan::JsPlan,
    runtime::{HASH_PREAMBLE, LEXER_PREAMBLE, MAP_PREAMBLE, PARSE_PREAMBLE, PARSER_PREAMBLE, PATH_PREAMBLE, REGEX_PREAMBLE, RUNTIME_PREAMBLE, URI_PREAMBLE},
    sourcemap::{EmittedLine, base64_encode, build_source_map},
};
use telora_core::mir::{SealedExecutable, TypeConstructor as T};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceMapMode {
    #[default]
    None,
    External,
    Inline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsModuleFormat {
    #[default]
    Esm,
    Iife,
}

#[derive(Clone, Debug, Default)]
pub struct CompileJsOptions {
    pub source_map: SourceMapMode,
    pub generated_file: Option<String>,
    pub source_map_url: Option<String>,
    pub root_source_name: Option<String>,
    pub provenance: bool,
    pub format: JsModuleFormat,
}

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
    pub source_map: Option<String>,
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
    compile_exports_with_options(exports, &CompileJsOptions::default())
}

pub fn compile_exports_with_options(
    exports: &[(&str, &SealedExecutable<'_>)],
    options: &CompileJsOptions,
) -> Result<CompiledJsBundle, String> {
    if exports.is_empty() {
        return Err("telora-js: expected at least one export".into());
    }
    let mir = exports[0].1.sealed_mir().mir();
    let layout = JsTypeRegistry::build(mir)?;
    let plan = JsPlan::from_exports(exports)?;
    let root_source_id = mir.hir[plan.roots[0].1.node.index()].location.source;
    let mut emitter = Emitter::new(
        mir,
        &plan,
        &layout,
        options.provenance,
        Some(root_source_id),
        options.root_source_name.as_deref(),
    );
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

    let mut body_lines: Vec<EmittedLine> = Vec::new();
    let srcs_json = serde_json::to_string(&emitter.loc_sources).unwrap_or_else(|_| "[]".into());
    let locs_json = serde_json::to_string(&emitter.loc_entries).unwrap_or_else(|_| "[]".into());
    body_lines.push(EmittedLine {
        text: format!("const __SRCS = {srcs_json};"),
        loc: None,
    });
    body_lines.push(EmittedLine {
        text: format!("const __LOCS = {locs_json};"),
        loc: None,
    });
    for line in RUNTIME_PREAMBLE.trim().lines() {
        body_lines.push(EmittedLine {
            text: line.to_owned(),
            loc: None,
        });
    }
    if emitter.needs_map {
        for line in MAP_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if emitter.needs_regex {
        for line in REGEX_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if emitter.needs_parse {
        for line in PARSE_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if emitter.needs_path {
        for line in PATH_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if emitter.needs_uri {
        for line in URI_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if emitter.needs_hash {
        for line in HASH_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if emitter.needs_lexer {
        for line in LEXER_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if emitter.needs_parser {
        for line in PARSER_PREAMBLE.trim().lines() {
            body_lines.push(EmittedLine {
                text: line.to_owned(),
                loc: None,
            });
        }
    }
    if !emitter.extra_fns.is_empty() {
        body_lines.push(EmittedLine {
            text: String::new(),
            loc: None,
        });
        for block in &emitter.extra_fns {
            for line in block.lines() {
                body_lines.push(EmittedLine {
                    text: line.to_owned(),
                    loc: None,
                });
            }
        }
    }
    if !emitter.demands.is_empty() {
        body_lines.push(EmittedLine {
            text: String::new(),
            loc: None,
        });
        body_lines.extend(emitter.demands);
    }
    body_lines.push(EmittedLine {
        text: String::new(),
        loc: None,
    });
    body_lines.push(EmittedLine {
        text: format!("return {{ {} }};", return_entries.join(", ")),
        loc: None,
    });

    let mut all_lines = Vec::with_capacity(body_lines.len() + 4);
    match options.format {
        JsModuleFormat::Esm => {
            all_lines.push(EmittedLine {
                text: "export function createModule(ctx = {}) {".into(),
                loc: None,
            });
            for mut line in body_lines {
                if !line.text.is_empty() {
                    line.text.insert_str(0, "  ");
                }
                all_lines.push(line);
            }
            all_lines.push(EmittedLine {
                text: "}".into(),
                loc: None,
            });
            all_lines.push(EmittedLine {
                text: "export default createModule;".into(),
                loc: None,
            });
        }
        JsModuleFormat::Iife => {
            all_lines.push(EmittedLine {
                text: "(function createModule(ctx = {}) {".into(),
                loc: None,
            });
            for mut line in body_lines {
                if !line.text.is_empty() {
                    line.text.insert_str(0, "  ");
                }
                all_lines.push(line);
            }
            all_lines.push(EmittedLine {
                text: "})".into(),
                loc: None,
            });
        }
    }

    let mut source = all_lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    source.push('\n');

    let source_map = if options.source_map == SourceMapMode::None {
        None
    } else {
        let root_source_id = mir.hir[plan.roots[0].1.node.index()].location.source;
        let map_json = build_source_map(
            mir,
            &all_lines,
            options.generated_file.as_deref(),
            Some(root_source_id),
            options.root_source_name.as_deref(),
        );
        match options.source_map {
            SourceMapMode::None => None,
            SourceMapMode::External => {
                if let Some(url) = &options.source_map_url {
                    source.push_str(&format!("//# sourceMappingURL={url}\n"));
                }
                Some(map_json)
            }
            SourceMapMode::Inline => {
                let encoded = base64_encode(map_json.as_bytes());
                source.push_str(&format!(
                    "//# sourceMappingURL=data:application/json;base64,{encoded}\n"
                ));
                Some(map_json)
            }
        }
    };

    Ok(CompiledJsBundle {
        source,
        exports: export_meta,
        source_map,
    })
}
