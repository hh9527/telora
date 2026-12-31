use clap::{Args, Parser, Subcommand};
use serde_json::json;
use std::env;
use std::path::PathBuf;
use telora_core::DataLimits;
mod build_cli;
mod eval_cli;
mod fix_cli;
mod fmt_cli;
mod js_cli;
mod service_host_cli;
mod source_arg;
mod static_cli;
mod wasm_cli;
use telora::static_input;
mod test_cli;
use eval_cli::EvalArgs;
use source_arg::{NamedSource, parse_named_source};
use telora::package_host;

static EXECUTION_OPTIONS: std::sync::OnceLock<(
    Option<u64>,
    Option<u64>,
    Option<u64>,
    bool,
    Option<u64>,
    Option<u64>,
)> = std::sync::OnceLock::new();
const QUERY_SCHEMA: &str = "telora.query/v1";

struct ExecutionConfig {
    buildtime_fuel: u64,
    buildtime_memory_limit: usize,
    initialization_fuel: u64,
    request_fuel: u64,
    memory_limit: usize,
    report_usage: bool,
    data_limits: DataLimits,
}

impl ExecutionConfig {
    pub(crate) fn plugin_limits(&self) -> telora_wasm_gc::auto_impl::PluginLimits {
        telora_wasm_gc::auto_impl::PluginLimits {
            fuel_budget: self.buildtime_fuel,
            memory_limit: self.buildtime_memory_limit,
        }
    }
}

fn execution_config() -> ExecutionConfig {
    execution_config_for(telora_core::RuntimeOptions::default()).expect("validated CLI limits")
}

pub(crate) fn service_host_limits(
    publication: Option<&telora_wasm_gc::artifact::GcPublication>,
) -> (u64, u64, usize) {
    let default_cfg = execution_config();
    let (cli_init, cli_req, cli_mem, _, _, _) = *EXECUTION_OPTIONS
        .get()
        .unwrap_or(&(None, None, None, false, None, None));
    let init_fuel = match (cli_init, publication) {
        (Some(_), _) | (None, None) => default_cfg.initialization_fuel,
        (None, Some(p)) => p.initialization_fuel,
    };
    let request_fuel = match (cli_req, publication) {
        (Some(_), _) | (None, None) => default_cfg.request_fuel,
        (None, Some(p)) => p.request_fuel,
    };
    let memory_limit = match (cli_mem, publication) {
        (Some(_), _) | (None, None) => default_cfg.memory_limit,
        (None, Some(p)) => p.memory_limit as usize,
    };
    (init_fuel, request_fuel, memory_limit)
}

fn execution_config_for(
    mut runtime: telora_core::RuntimeOptions,
) -> Result<ExecutionConfig, String> {
    let (initialization_fuel, request_fuel, memory, report_usage, buildtime_fuel, buildtime_memory) =
        *EXECUTION_OPTIONS
            .get()
            .unwrap_or(&(None, None, None, false, None, None));
    if let Some(fuel) = initialization_fuel {
        runtime.initialization_fuel = fuel;
    }
    if let Some(fuel) = request_fuel {
        runtime.request_fuel = fuel;
    }
    if let Some(memory) = memory {
        runtime.memory_limit = memory;
    }
    if let Some(fuel) = buildtime_fuel {
        runtime.buildtime_fuel = fuel;
    }
    if let Some(memory) = buildtime_memory {
        runtime.buildtime_memory_limit = memory;
    }
    let (buildtime_fuel, buildtime_memory_limit) = runtime.buildtime_limits()?;
    let (initialization_fuel, request_fuel, memory_limit) = runtime.limits()?;
    Ok(ExecutionConfig {
        buildtime_fuel,
        buildtime_memory_limit,
        initialization_fuel,
        request_fuel,
        memory_limit,
        report_usage,
        data_limits: DataLimits::default(),
    })
}

fn main() {
    let cli = Cli::parse();
    EXECUTION_OPTIONS
        .set((
            cli.initialization_fuel,
            cli.request_fuel,
            cli.with_memory_limit,
            cli.report_usage,
            cli.buildtime_fuel,
            cli.buildtime_memory_limit,
        ))
        .expect("execution configuration is initialized once");
    telora::static_input::set_cli_buildtime_overrides(cli.buildtime_fuel, cli.buildtime_memory_limit);
    match run_cli(cli) {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(error) => {
            emit_stderr(json!({
                "schema": "telora.error/v1",
                "record": "error",
                "message": error,
            }))
            .expect("the CLI error record is JSON serializable");
            std::process::exit(1);
        }
    }
}

#[derive(Parser)]
#[command(name = "telora", version, about = "The Telora language toolchain")]
struct Cli {
    /// Build-time computation fuel in millions, independent of initialization/run.
    #[arg(long, global = true, value_parser = clap::value_parser!(u64).range(1..=u64::MAX / 1_000_000))]
    buildtime_fuel: Option<u64>,
    /// Build-time Wasm memory budget in MiB; also bounds managed allocation.
    #[arg(long, global = true, value_parser = clap::value_parser!(u64).range(1..=(usize::MAX as u64) / (1 << 20)))]
    buildtime_memory_limit: Option<u64>,
    /// Initialization fuel budget in millions (1 = 1,000,000 fuel).
    #[arg(long, global = true, value_parser = clap::value_parser!(u64).range(1..=u64::MAX / 1_000_000))]
    initialization_fuel: Option<u64>,
    /// Request fuel budget in millions (1 = 1,000,000 fuel).
    #[arg(long, global = true, value_parser = clap::value_parser!(u64).range(1..=u64::MAX / 1_000_000))]
    request_fuel: Option<u64>,
    /// Shared runtime initialization/request memory budget in MiB.
    #[arg(long, global = true, value_parser = clap::value_parser!(u64).range(1..=(usize::MAX as u64) / (1 << 20)))]
    with_memory_limit: Option<u64>,
    /// Emit an informational JSON diagnostic with execution usage to stderr.
    #[arg(long, global = true)]
    report_usage: bool,
    /// Find telora-config.json upward from this path (default: current directory).
    #[arg(short = 'C', value_name = "CONTEXT")]
    context: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Format Telora source files without resolving imports or executing code.
    Fmt(fmt_cli::FmtArgs),
    /// Apply automated syntax migrations (such as legacy '#' comments to '//') to Telora source files.
    Fix(fix_cli::FixArgs),
    /// Compile MainService to a portable Wasm file (experimental publication format).
    Build(build_cli::BuildArgs),
    /// Evaluate one exported Value without an Entry or effect system.
    Eval(EvalArgs),
    /// Transform JSON input using the module's MainService.
    Run(RunArgs),
    /// Resolve package sources and rewrite telora-lock.json.
    Lock,
    /// Check modules through type closure or initialization and emit JSONL diagnostics.
    Check(CheckArgs),
    /// Initialize one test module and execute its directly exported Test values.
    Test(TestArgs),
    /// Query module and semantic facts as JSONL.
    #[command(visible_alias = "q")]
    Query(QueryArgs),
    /// Compile a transient Telora plan file to an ES Module using a prebuilt SDK artifact.
    CompileJs(js_cli::CompileJsArgs),
    /// Host a prebuilt SDK artifact over stdio JSONL for JS/Node consumers.
    SdkHost(js_cli::SdkHostArgs),
    /// Host a prebuilt WasmGC MainService artifact over stdio JSONL.
    ServiceHost(service_host_cli::ServiceHostArgs),
    /// Run the Language Server Protocol service over stdio.
    Lsp,
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    application: ApplicationArgs,
    /// Serve stdio+jsonl://, http://IP:PORT or http+unix:///absolute/path.sock.
    #[arg(long, value_name = "URI")]
    serve: Option<telora_run::transport::Bind>,
}

#[derive(Args)]
struct ApplicationArgs {
    #[arg(value_name = "MODULE")]
    module: String,
    /// Provide a named Value source: NAME=PATH or NAME=(file|stdin)+(json|yaml|toml)://PATH.
    #[arg(long = "source", value_name = "NAME=SOURCE", value_parser = parse_named_source)]
    sources: Vec<NamedSource>,
}

#[derive(Args)]
#[command(
    after_help = "Examples:\n  telora check @src/lib\n  telora -C examples/app check --lib\n  telora check --tests --only-types\n  telora check --lib --tests"
)]
struct CheckArgs {
    /// Solve types without executing tool, property, or runtime code.
    #[arg(long = "only-types")]
    types_only: bool,
    /// Export experimental MIR-derived layouts without execution.
    #[arg(long, hide = true, value_name = "FILENAME")]
    dump_types_layout: Option<PathBuf>,
    /// Check all declared modules in the current crate, including private modules.
    #[arg(long)]
    lib: bool,
    /// Check all modules recursively below the current crate's tests/ directory.
    #[arg(long)]
    tests: bool,
    /// Canonical module selector, such as @src/lib, @test/compiler, or std/string.
    #[arg(value_name = "MODULE_ID", required_unless_present_any = ["lib", "tests"], conflicts_with_all = ["lib", "tests"])]
    module_id: Option<String>,
}

#[derive(Args)]
struct TestArgs {
    /// Path below tests/, without .telora (for example parser/expressions).
    #[arg(value_name = "NAME", value_parser = parse_test_name)]
    name: String,
    /// Run direct Test exports whose names contain this substring.
    #[arg(short = 'p', long = "pattern", value_name = "SUBSTRING", value_parser = non_empty)]
    pattern: Option<String>,
}

fn parse_test_name(value: &str) -> Result<String, String> {
    if value.is_empty()
        || value.contains(['\\', ':', '@', '*', '?', '[', ']'])
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || std::path::Path::new(value).extension().is_some()
    {
        return Err("expected a normalized test name below tests/, without a file suffix".into());
    }
    Ok(value.to_owned())
}

#[derive(Args)]
#[command(
    after_help = "Examples:\n  telora query modules\n  telora q modules -p std/\n  telora query exports @src/lib\n  telora query at @src/lib -k type,def -p Query\n  telora query at @src/lib:13:0"
)]
struct QueryArgs {
    #[command(subcommand)]
    command: QueryCommand,
}

#[derive(Subcommand)]
enum QueryCommand {
    /// List this crate's public/private modules, built-ins, and external public modules.
    Modules(QueryModulesArgs),
    /// Query a module's public interface.
    Exports(QueryExportsArgs),
    /// Query local symbols in a module, or semantic facts at a source position.
    At(QueryAtArgs),
    /// Query inherent impl methods and associated functions in a module.
    Methods(QueryMethodsArgs),
}

#[derive(Args)]
struct QueryModulesArgs {
    /// Filter canonical module IDs by a literal substring.
    #[arg(short = 'p', long = "pattern", value_name = "SUBSTRING", value_parser = non_empty)]
    pattern: Option<String>,
}

#[derive(Args)]
struct QueryExportsArgs {
    /// Module selector, such as @src/lib or std/string.
    #[arg(value_name = "MODULE_ID")]
    module_id: String,
    /// Filter public export names by a literal substring.
    #[arg(short = 'p', long = "pattern", value_name = "SUBSTRING", value_parser = non_empty)]
    pattern: Option<String>,
}

#[derive(Args)]
struct QueryAtArgs {
    /// Module ID with an optional one-based line and zero-based UTF-8 column.
    #[arg(value_name = "MODULE_ID[:LINE[:COLUMN]]", value_parser = parse_module_selector)]
    selector: ModuleSelector,
    /// Filter local symbol names by a literal substring; invalid with a position.
    #[arg(short = 'p', long = "pattern", value_name = "SUBSTRING", value_parser = non_empty)]
    pattern: Option<String>,
    /// Query only these definition kinds: type, let, def, use.
    #[arg(short = 'k', long = "kind", value_name = "KINDS", value_parser = parse_kinds)]
    kinds: Option<KindSet>,
}

#[derive(Args)]
struct QueryMethodsArgs {
    /// Module selector, such as @src/lib or std/array.
    #[arg(value_name = "MODULE_ID")]
    module_id: String,
    /// Filter impl target type names by a literal substring.
    #[arg(short = 't', long = "type", value_name = "SUBSTRING", value_parser = non_empty)]
    target: Option<String>,
    /// Filter method names by a literal substring.
    #[arg(short = 'p', long = "pattern", value_name = "SUBSTRING", value_parser = non_empty)]
    pattern: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum ShowKind {
    Type,
    Let,
    Def,
    Use,
}

#[derive(Clone)]
struct KindSet(Vec<ShowKind>);

#[derive(Clone, Copy)]
struct QueryPosition {
    line: usize,
    column: Option<usize>,
}

#[derive(Clone)]
struct ModuleSelector {
    module_id: String,
    position: Option<QueryPosition>,
}

fn non_empty(value: &str) -> Result<String, String> {
    (!value.is_empty())
        .then(|| value.to_owned())
        .ok_or_else(|| "pattern must not be empty".into())
}

fn parse_kinds(value: &str) -> Result<KindSet, String> {
    let mut kinds = value
        .split(',')
        .map(|item| match item {
            "type" => Ok(ShowKind::Type),
            "let" => Ok(ShowKind::Let),
            "def" => Ok(ShowKind::Def),
            "use" => Ok(ShowKind::Use),
            _ => Err(format!("unknown definition kind {item:?}")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if kinds.is_empty() {
        return Err("kind list must not be empty".into());
    }
    kinds.sort();
    kinds.dedup();
    Ok(KindSet(kinds))
}

fn parse_module_selector(value: &str) -> Result<ModuleSelector, String> {
    let parts = value.split(':').collect::<Vec<_>>();
    if parts.is_empty() || parts.len() > 3 || parts[0].is_empty() {
        return Err("expected MODULE_ID[:LINE[:COLUMN]]".into());
    }
    if parts.len() == 1 {
        return Ok(ModuleSelector {
            module_id: parts[0].to_owned(),
            position: None,
        });
    }
    let line = parts[1]
        .parse::<usize>()
        .map_err(|_| format!("invalid line {:?}", parts[1]))?;
    if line == 0 {
        return Err("line must be positive".into());
    }
    let column = parts
        .get(2)
        .map(|raw| {
            raw.parse::<usize>()
                .map_err(|_| format!("invalid column {raw:?}"))
        })
        .transpose()?;
    Ok(ModuleSelector {
        module_id: parts[0].to_owned(),
        position: Some(QueryPosition { line, column }),
    })
}

fn run_cli(cli: Cli) -> Result<i32, String> {
    let context = command_context(cli.context)?;
    match cli.command {
        Command::Fmt(arguments) => fmt_cli::run(context, arguments),
        Command::Fix(arguments) => fix_cli::run(context, arguments),
        Command::Build(arguments) => build_cli::execute(context, arguments),
        Command::Eval(arguments) => eval_cli::run(context, arguments),
        Command::Run(arguments) => {
            wasm_cli::run::execute(context, arguments.application, arguments.serve)
        }
        Command::Lock => package_host::lock(&context)
            .and_then(|path| emit(json!(display_host_path(&path))).map(|()| 0)),
        Command::Check(arguments) => check_command(context, arguments, "telora.check/v1"),
        Command::Test(arguments) => {
            test_cli::run(context, &arguments.name, arguments.pattern.as_deref())
        }
        Command::Query(arguments) => static_cli::query(context, arguments),
        Command::CompileJs(arguments) => js_cli::compile_js(arguments),
        Command::SdkHost(arguments) => js_cli::sdk_host(arguments),
        Command::ServiceHost(arguments) => service_host_cli::execute(arguments),
        Command::Lsp => lsp_command(context).map(|()| 0),
    }
}

fn lsp_command(root: PathBuf) -> Result<(), String> {
    telora::lsp::run_stdio(root).map_err(|error| error.to_string())
}

// Display only: filesystem operations keep their canonical verbatim paths.
fn display_host_path(path: &std::path::Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(local) = text.strip_prefix(r"\\?\") {
            return local.to_owned();
        }
    }
    text.into_owned()
}

fn command_context(context: Option<PathBuf>) -> Result<PathBuf, String> {
    context
        .map_or_else(env::current_dir, Ok)
        .map_err(|error| format!("cannot determine context: {error}"))
}

fn check_command(context: PathBuf, arguments: CheckArgs, schema: &str) -> Result<i32, String> {
    static_cli::check(context, arguments, schema)
}

fn kind_name(kind: ShowKind) -> &'static str {
    match kind {
        ShowKind::Type => "type",
        ShowKind::Let => "let",
        ShowKind::Def => "def",
        ShowKind::Use => "use",
    }
}
fn emit(record: serde_json::Value) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string(&record).map_err(|e| e.to_string())?
    );
    Ok(())
}
fn emit_stderr(record: serde_json::Value) -> Result<(), String> {
    eprintln!(
        "{}",
        serde_json::to_string(&record).map_err(|error| error.to_string())?
    );
    Ok(())
}
