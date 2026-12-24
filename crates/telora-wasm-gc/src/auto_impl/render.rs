use super::input::{MetaLoc, MetaSym, MetaTypeDecl, MetaTypeRef};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Clone, Debug, Deserialize)]
pub enum MetaExpr {
    Var(String),
    SelfField(String),
    Call((Box<MetaExpr>, Vec<MetaExpr>)),
    MethodCall((Box<MetaExpr>, String, Vec<MetaExpr>)),
    FieldAccess((Box<MetaExpr>, String)),
    Binary((String, Box<MetaExpr>, Box<MetaExpr>)),
    If((Box<MetaExpr>, Box<MetaExpr>, Box<MetaExpr>)),
    SymRef((MetaSym, Vec<MetaExpr>)),
    TraitMethod((MetaSym, String, Vec<DeserializeTypeRef>, Vec<MetaExpr>)),
    Lambda((Vec<String>, Box<MetaExpr>)),
    Let((String, Box<MetaExpr>, Box<MetaExpr>)),
    Block((Vec<(String, MetaExpr)>, Box<MetaExpr>)),
    Match((Box<MetaExpr>, Vec<(String, Vec<String>, MetaExpr)>)),
    LitInt(i64),
    LitFloat(f64),
    LitString(String),
    LitBool(bool),
    LitUnit,
    ArrayLit(Vec<MetaExpr>),
    TupleLit(Vec<MetaExpr>),
    DictLit(Vec<(String, MetaExpr)>),
    RecordLit((MetaSym, Vec<(String, MetaExpr)>)),
    RawExprRef(String),
}

#[derive(Clone, Debug, Deserialize)]
pub enum DeserializeTypeRef {
    Named((MetaSym, Vec<DeserializeTypeRef>)),
    Param(String),
    Tuple(Vec<DeserializeTypeRef>),
    Array(Box<DeserializeTypeRef>),
    Option(Box<DeserializeTypeRef>),
    Int,
    Float,
    String,
    Bool,
    Bytes,
    Unit,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MetaImplMethod {
    pub name: String,
    pub body: MetaExpr,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MetaImplBound {
    pub param: String,
    pub trait_sym: MetaSym,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MetaAutoImplOutput {
    pub bounds: Vec<MetaImplBound>,
    pub methods: Vec<MetaImplMethod>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MetaDiagnostic {
    pub message: String,
    pub loc: Option<MetaLoc>,
}

#[derive(Clone, Debug, Deserialize)]
pub enum PluginResult {
    Ok(MetaAutoImplOutput),
    Err(MetaDiagnostic),
}

fn use_path_for_module(target_module: &str, module: &str) -> String {
    if module.starts_with("std/") {
        return module.replace('/', "::");
    }
    let target_crate = target_module.split('/').next().unwrap_or("");
    if !target_crate.is_empty() && module == target_crate {
        return "crate".to_owned();
    }
    if !target_crate.is_empty()
        && let Some(rest) = module.strip_prefix(&format!("{target_crate}/"))
    {
        return format!("crate::{}", rest.replace('/', "::"));
    }
    module.replace('/', "::")
}

struct AliasEnv<'a> {
    target_module: &'a str,
    target_enum_prefix: Option<(&'a str, BTreeSet<&'a str>)>,
    aliases: BTreeMap<String, String>,
}

impl<'a> AliasEnv<'a> {
    fn collect_expr(expr: &MetaExpr, modules: &mut BTreeSet<String>) {
        match expr {
            MetaExpr::Var(_) | MetaExpr::SelfField(_) | MetaExpr::RawExprRef(_) => {}
            MetaExpr::LitInt(_)
            | MetaExpr::LitFloat(_)
            | MetaExpr::LitString(_)
            | MetaExpr::LitBool(_)
            | MetaExpr::LitUnit => {}
            MetaExpr::Call((callee, args)) => {
                Self::collect_expr(callee, modules);
                for arg in args {
                    Self::collect_expr(arg, modules);
                }
            }
            MetaExpr::MethodCall((recv, _, args)) => {
                Self::collect_expr(recv, modules);
                for arg in args {
                    Self::collect_expr(arg, modules);
                }
            }
            MetaExpr::FieldAccess((recv, _)) => Self::collect_expr(recv, modules),
            MetaExpr::Binary((_, l, r)) => {
                Self::collect_expr(l, modules);
                Self::collect_expr(r, modules);
            }
            MetaExpr::If((c, t, e)) => {
                Self::collect_expr(c, modules);
                Self::collect_expr(t, modules);
                Self::collect_expr(e, modules);
            }
            MetaExpr::SymRef((sym, args)) => {
                if !sym.module.is_empty() {
                    modules.insert(sym.module.clone());
                }
                for arg in args {
                    Self::collect_expr(arg, modules);
                }
            }
            MetaExpr::TraitMethod((sym, _, tys, args)) => {
                if !sym.module.is_empty() {
                    modules.insert(sym.module.clone());
                }
                for ty in tys {
                    Self::collect_type_ref(ty, modules);
                }
                for arg in args {
                    Self::collect_expr(arg, modules);
                }
            }
            MetaExpr::Lambda((_, body)) => Self::collect_expr(body, modules),
            MetaExpr::Let((_, val, body)) => {
                Self::collect_expr(val, modules);
                Self::collect_expr(body, modules);
            }
            MetaExpr::Block((lets, tail)) => {
                for (_, val) in lets {
                    Self::collect_expr(val, modules);
                }
                Self::collect_expr(tail, modules);
            }
            MetaExpr::Match((scrut, arms)) => {
                Self::collect_expr(scrut, modules);
                for (_, _, body) in arms {
                    Self::collect_expr(body, modules);
                }
            }
            MetaExpr::ArrayLit(items) | MetaExpr::TupleLit(items) => {
                for item in items {
                    Self::collect_expr(item, modules);
                }
            }
            MetaExpr::DictLit(fields) => {
                for (_, val) in fields {
                    Self::collect_expr(val, modules);
                }
            }
            MetaExpr::RecordLit((sym, fields)) => {
                if !sym.module.is_empty() {
                    modules.insert(sym.module.clone());
                }
                for (_, val) in fields {
                    Self::collect_expr(val, modules);
                }
            }
        }
    }

    fn collect_type_ref(ty: &DeserializeTypeRef, modules: &mut BTreeSet<String>) {
        match ty {
            DeserializeTypeRef::Named((sym, args)) => {
                if !sym.module.is_empty() {
                    modules.insert(sym.module.clone());
                }
                for arg in args {
                    Self::collect_type_ref(arg, modules);
                }
            }
            DeserializeTypeRef::Tuple(items) => {
                for item in items {
                    Self::collect_type_ref(item, modules);
                }
            }
            DeserializeTypeRef::Array(inner) | DeserializeTypeRef::Option(inner) => {
                Self::collect_type_ref(inner, modules);
            }
            _ => {}
        }
    }

    fn build(
        target_module: &'a str,
        target: &'a MetaTypeDecl,
        trait_sym: &MetaSym,
        output: &MetaAutoImplOutput,
        unique_tag: &str,
    ) -> Self {
        let mut modules = BTreeSet::new();
        if !trait_sym.module.is_empty() {
            modules.insert(trait_sym.module.clone());
        }
        for bound in &output.bounds {
            if !bound.trait_sym.module.is_empty() {
                modules.insert(bound.trait_sym.module.clone());
            }
        }
        for method in &output.methods {
            Self::collect_expr(&method.body, &mut modules);
        }
        modules.remove(target_module);
        modules.remove("");
        let mut aliases = BTreeMap::new();
        for (idx, module) in modules.into_iter().enumerate() {
            aliases.insert(module, format!("__ai_{unique_tag}_m{idx}"));
        }
        let target_enum_prefix = if matches!(target.kind, super::input::MetaTypeKind::Enum) {
            Some((
                target.sym.name.as_str(),
                target.variants.iter().map(|v| v.name.as_str()).collect(),
            ))
        } else {
            None
        };
        Self {
            target_module,
            target_enum_prefix,
            aliases,
        }
    }

    fn sym_ref(&self, sym: &MetaSym) -> String {
        if sym.module.is_empty() || sym.module == self.target_module {
            sym.name.clone()
        } else if let Some(alias) = self.aliases.get(&sym.module) {
            format!("{alias}::{}", sym.name)
        } else {
            sym.name.clone()
        }
    }

    fn render_type_ref(&self, ty: &DeserializeTypeRef) -> String {
        match ty {
            DeserializeTypeRef::Int => "Int".into(),
            DeserializeTypeRef::Float => "Float".into(),
            DeserializeTypeRef::String => "String".into(),
            DeserializeTypeRef::Bool => "Bool".into(),
            DeserializeTypeRef::Bytes => "Bytes".into(),
            DeserializeTypeRef::Unit => "Unit".into(),
            DeserializeTypeRef::Param(name) => name.clone(),
            DeserializeTypeRef::Array(inner) => format!("Array({})", self.render_type_ref(inner)),
            DeserializeTypeRef::Option(inner) => {
                format!("Option({})", self.render_type_ref(inner))
            }
            DeserializeTypeRef::Tuple(items) => {
                let parts: Vec<_> = items.iter().map(|t| self.render_type_ref(t)).collect();
                format!("({})", parts.join(", "))
            }
            DeserializeTypeRef::Named((sym, args)) => {
                let head = self.sym_ref(sym);
                if args.is_empty() {
                    head
                } else {
                    let parts: Vec<_> = args.iter().map(|a| self.render_type_ref(a)).collect();
                    format!("{head}({})", parts.join(", "))
                }
            }
        }
    }
}

fn escape_telora_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render_expr(env: &AliasEnv<'_>, expr: &MetaExpr) -> Result<String, String> {
    Ok(match expr {
        MetaExpr::Var(name) => name.clone(),
        MetaExpr::SelfField(field) => format!("self.{field}"),
        MetaExpr::Call((callee, args)) => {
            let callee = render_expr(env, callee)?;
            let args: Vec<_> = args
                .iter()
                .map(|a| render_expr(env, a))
                .collect::<Result<_, _>>()?;
            format!("({callee})({})", args.join(", "))
        }
        MetaExpr::MethodCall((recv, method, args)) => {
            let recv = render_expr(env, recv)?;
            let args: Vec<_> = args
                .iter()
                .map(|a| render_expr(env, a))
                .collect::<Result<_, _>>()?;
            format!("{recv}.{method}({})", args.join(", "))
        }
        MetaExpr::FieldAccess((recv, field)) => {
            let recv = render_expr(env, recv)?;
            format!("({recv}).{field}")
        }
        MetaExpr::Binary((op, lhs, rhs)) => {
            let lhs = render_expr(env, lhs)?;
            let rhs = render_expr(env, rhs)?;
            format!("({lhs} {op} {rhs})")
        }
        MetaExpr::If((cond, then_expr, else_expr)) => {
            let cond = render_expr(env, cond)?;
            let then_expr = render_expr(env, then_expr)?;
            let else_expr = render_expr(env, else_expr)?;
            format!("if {cond} {{ {then_expr} }} else {{ {else_expr} }}")
        }
        MetaExpr::SymRef((sym, args)) => {
            let head = env.sym_ref(sym);
            if args.is_empty() {
                head
            } else {
                let args: Vec<_> = args
                    .iter()
                    .map(|a| render_expr(env, a))
                    .collect::<Result<_, _>>()?;
                format!("{head}({})", args.join(", "))
            }
        }
        MetaExpr::TraitMethod((trait_sym, method, type_args, args)) => {
            let args: Vec<_> = args
                .iter()
                .map(|a| render_expr(env, a))
                .collect::<Result<_, _>>()?;
            if type_args.is_empty() {
                format!("{}::{method}({})", env.sym_ref(trait_sym), args.join(", "))
            } else {
                let tys: Vec<_> = type_args.iter().map(|t| env.render_type_ref(t)).collect();
                format!(
                    "{}({}).{method}({})",
                    env.sym_ref(trait_sym),
                    tys.join(", "),
                    args.join(", ")
                )
            }
        }
        MetaExpr::Lambda((params, body)) => {
            let body = render_expr(env, body)?;
            format!("fn({}) {{ {body} }}", params.join(", "))
        }
        MetaExpr::Let((name, val, body)) => {
            let val = render_expr(env, val)?;
            let body = render_expr(env, body)?;
            format!("{{ let {name} = {val}; {body} }}")
        }
        MetaExpr::Block((lets, tail)) => {
            let mut out = String::from("{ ");
            for (name, val) in lets {
                let val = render_expr(env, val)?;
                let _ = write!(out, "let {name} = {val}; ");
            }
            out.push_str(&render_expr(env, tail)?);
            out.push_str(" }");
            out
        }
        MetaExpr::Match((scrut, arms)) => {
            let scrut = render_expr(env, scrut)?;
            let mut out = format!("match {scrut} {{ ");
            for (variant, bindings, body) in arms {
                let body = render_expr(env, body)?;
                let qualified = match &env.target_enum_prefix {
                    Some((prefix, known))
                        if !variant.contains("::") && known.contains(variant.as_str()) =>
                    {
                        format!("{prefix}::{variant}")
                    }
                    _ => variant.clone(),
                };
                let pattern = if bindings.is_empty() {
                    qualified
                } else if bindings.len() == 1 {
                    format!("{qualified}({})", bindings[0])
                } else {
                    format!("{qualified}(({}))", bindings.join(", "))
                };
                let _ = write!(out, "{pattern} => {body}, ");
            }
            out.push('}');
            out
        }
        MetaExpr::LitInt(v) => v.to_string(),
        MetaExpr::LitFloat(v) => {
            if v.fract() == 0.0 && v.is_finite() {
                format!("{v:.1}")
            } else {
                v.to_string()
            }
        }
        MetaExpr::LitString(s) => escape_telora_string(s),
        MetaExpr::LitBool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        MetaExpr::LitUnit => "()".into(),
        MetaExpr::ArrayLit(items) => {
            let items: Vec<_> = items
                .iter()
                .map(|item| render_expr(env, item))
                .collect::<Result<_, _>>()?;
            format!("[{}]", items.join(", "))
        }
        MetaExpr::TupleLit(items) => {
            let items: Vec<_> = items
                .iter()
                .map(|item| render_expr(env, item))
                .collect::<Result<_, _>>()?;
            if items.len() == 1 {
                format!("({},)", items[0])
            } else {
                format!("({})", items.join(", "))
            }
        }
        MetaExpr::DictLit(fields) => {
            let mut entries = Vec::with_capacity(fields.len());
            for (key, val) in fields {
                entries.push(format!("{key}: {}", render_expr(env, val)?));
            }
            format!("{{ {} }}", entries.join(", "))
        }
        MetaExpr::RecordLit((sym, fields)) => {
            let mut entries = Vec::with_capacity(fields.len());
            for (key, val) in fields {
                entries.push(format!("{key}: {}", render_expr(env, val)?));
            }
            if sym.name.is_empty() {
                format!("{{ {} }}", entries.join(", "))
            } else {
                format!("{{ {} }}.ty!({})", entries.join(", "), env.sym_ref(sym))
            }
        }
        MetaExpr::RawExprRef(raw) => format!("({raw})"),
    })
}

pub fn render_auto_impl_snippet(
    target_module: &str,
    target: &MetaTypeDecl,
    trait_sym: &MetaSym,
    output: &MetaAutoImplOutput,
    unique_tag: &str,
) -> Result<String, String> {
    let env = AliasEnv::build(target_module, target, trait_sym, output, unique_tag);
    let mut out = String::new();
    out.push('\n');
    for (module, alias) in &env.aliases {
        let path = use_path_for_module(target_module, module);
        let _ = writeln!(out, "use {path} as {alias};");
    }

    let mut bounds_by_param: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for bound in &output.bounds {
        bounds_by_param
            .entry(bound.param.as_str())
            .or_default()
            .push(env.sym_ref(&bound.trait_sym));
    }

    let target_name = &target.sym.name;
    let trait_ref = env.sym_ref(trait_sym);
    if target.type_params.is_empty() {
        let _ = writeln!(out, "impl {trait_ref} for {target_name} {{");
    } else {
        let param_decls: Vec<_> = target
            .type_params
            .iter()
            .map(|p| {
                if let Some(traits) = bounds_by_param.get(p.as_str()) {
                    format!("{p}: {}", traits.join(" + "))
                } else {
                    p.clone()
                }
            })
            .collect();
        let param_args = target.type_params.join(", ");
        let _ = writeln!(
            out,
            "impl({}) {trait_ref} for {target_name}({param_args}) {{",
            param_decls.join(", ")
        );
    }

    for method in &output.methods {
        let body = render_expr(&env, &method.body)?;
        let _ = writeln!(out, "    def {} = {body};", method.name);
    }
    out.push_str("};\n");
    Ok(out)
}

pub fn render_type_ref_preview(ty: &MetaTypeRef) -> String {
    let _ = ty;
    String::new()
}
