use super::*;

fn service_fixture() -> PathBuf {
    let cwd = fixture();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/transform_service/src/main.telora"),
        cwd.join("src/main.telora"),
    )
    .unwrap();
    cwd
}

fn method_request(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(input) => serde_json::json!({"method":"transform","input":input}).to_string(),
        Err(_) => raw.to_owned(),
    }
}

#[test]
fn direct_single_service_entry_is_rejected() {
    let cwd = fixture();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy-single-service.telora"),
        cwd.join("src/main.telora"),
    )
    .unwrap();
    let mut command = telora(&cwd);
    command.args(["build", "@src/main", "-o", "app.wasm"]);
    let output = command.output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ServiceCollection"), "{stderr}");
}

#[test]
fn collection_runs_from_source_and_artifact() {
    let cwd = fixture();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/service-collection.telora"),
        cwd.join("src/main.telora"),
    )
    .unwrap();
    let query = br#"{"method":"increment","input":41}"#;
    let mut command = telora(&cwd);
    command.args(["run", "@src/main"]);
    let output = input_command(command, query);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), 42);

    let mut build = telora(&cwd);
    build.args(["build", "@src/main", "-o", "app.wasm"]);
    let output = build.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(cwd.join("app.wasm")).unwrap();
    let mut runner = telora_run::Runner::load(&bytes, telora_run::Options::default()).unwrap();
    assert!(runner.initialize(&[]).unwrap().is_empty());
    let response: Value = serde_json::from_slice(&runner.request(query).unwrap()).unwrap();
    assert_eq!(response["ok"], 42);
    let http = br#"{"http":{"method":"GET","path":"/details/abc","query":""},"input":null}"#;
    let response: Value = serde_json::from_slice(&runner.request(http).unwrap()).unwrap();
    assert_eq!(
        response["ok"],
        serde_json::json!({"path":{"id":"abc"},"query":""})
    );
    let missing = br#"{"http":{"method":"GET","path":"/missing"},"input":null}"#;
    let response: Value = serde_json::from_slice(&runner.request(missing).unwrap()).unwrap();
    assert_eq!(response["httpStatus"], 404);
}

#[test]
fn publication_compiles_modules_and_runs_without_original_files() {
    let cwd = fixture();
    fs::write(
        cwd.join("src/main.telora"),
        r#"
        // SOURCE_ONLY_PROGRAM_230
        use std::transform_service as service;
        use std::value::{Value};
        data js = import(json) "@src/module.json";
        @service::ServiceSources::source("external")
        type Model = struct {external: Value};
        impl service::TransformService for Model {
            def init = fn(ctx) { {external: ctx.sources.external}.ty!(Self) };
            def transform = fn(self, input) {
                Value::Object({modules: Value::Array([js]), external: self.external, input})
            };
        };
        @service::ServiceCollection
        pub type MainService = struct { @service::ServiceCollection::slot("transform") model: Model };
    "#,
    )
    .unwrap();
    fs::write(
        cwd.join("src/module.json"),
        r#"{"number":9223372036854775807,"text":"decoded\ntext"}"#,
    )
    .unwrap();

    let mut build = telora(&cwd);
    build.args(["build", "@src/main", "-o", "ordinary.wasm"]);
    let output = build.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(cwd.join("ordinary.wasm")).unwrap();
    assert!(
        !bytes
            .windows(b"SOURCE_ONLY_PROGRAM_230".len())
            .any(|part| part == b"SOURCE_ONLY_PROGRAM_230"),
        "source leaked"
    );
    assert!(
        !bytes
            .windows(b"external_value_only_230".len())
            .any(|part| part == b"external_value_only_230")
    );

    let mut has_manifest = false;
    let mut has_build = false;
    let mut has_data = false;
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        if let wasmparser::Payload::CustomSection(section) = payload.unwrap() {
            assert!(!matches!(
                section.name(),
                "telora.data" | "telora.tooling" | "telora.modules" | "name"
            ));
            match section.name() {
                "telora.gc.manifest" => has_manifest = true,
                "telora.gc.build" => has_build = true,
                "telora.gc.data" => has_data = true,
                _ => {}
            }
        }
    }
    assert!(has_manifest && has_build && has_data);

    fs::remove_dir_all(cwd.join("src")).unwrap();
    let mut runner = telora_run::Runner::load(&bytes, telora_run::Options::default()).unwrap();
    let external = telora_run::SourceInput {
        name: "external".into(),
        format: 1,
        data: br#"{"value":"external_value_only_230"}"#.to_vec(),
    };
    assert!(
        runner
            .initialize(std::slice::from_ref(&external))
            .unwrap()
            .is_empty()
    );
    for input in [41, 42] {
        let response: Value = serde_json::from_slice(
            &runner
                .request(method_request(&input.to_string()).as_bytes())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(response["error"], false, "{response}");
        assert_eq!(
            response["ok"],
            serde_json::json!({
                "modules": [{"number":i64::MAX,"text":"decoded\ntext"}],
                "external":{"value":"external_value_only_230"}, "input":input,
            })
        );
    }
}

#[test]
fn serve_flag_is_deferred() {
    let cwd = fixture();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/service-collection.telora"),
        cwd.join("src/main.telora"),
    )
    .unwrap();
    for target in ["http://127.0.0.1:0", "stdio+jsonl://"] {
        let output = telora(&cwd)
            .args(["run", "@src/main", "--serve", target])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{target}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("deferred"), "{target}: {stderr}");
    }
}

#[test]
fn build_publishes_final_fuel_budgets_and_runner_can_override_them() {
    let cwd = service_fixture();
    fs::write(
        cwd.join("telora-config.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "members": ["."],
            "runtime": {"initializationFuel": 11, "requestFuel": 13}
        }))
        .unwrap(),
    )
    .unwrap();
    let output = telora(&cwd)
        .args([
            "--initialization-fuel",
            "23",
            "--request-fuel",
            "31",
            "build",
            "@src/main",
            "-o",
            "app.wasm",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(cwd.join("app.wasm")).unwrap();
    let runner = telora_run::Runner::load(&bytes, telora_run::Options::default()).unwrap();
    assert_eq!(runner.publication.initialization_fuel, 23_000_000);
    assert_eq!(runner.publication.request_fuel, 31_000_000);
    assert_eq!(runner.usage().fuel_limit, 31_000_000);
    let runner = telora_run::Runner::load(
        &bytes,
        telora_run::Options {
            initialization_fuel: Some(41),
            request_fuel: Some(43),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(runner.usage().fuel_limit, 43_000_000);
    fs::remove_dir_all(cwd).unwrap();
}

#[test]
fn run_and_runner_share_the_same_static_entry_and_preserve_diagnostics() {
    let cwd = service_fixture();
    let mut command = telora(&cwd);
    command.args(["run", "@src/main"]);
    let result = input_command(command, method_request("42").as_bytes());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&result.stdout).unwrap(), 42);

    let mut bad = telora(&cwd);
    bad.args(["run", "@src/main"]);
    let failed = input_command(bad, method_request("null").as_bytes());
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("missing input"),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );

    let build = telora(&cwd)
        .args(["build", "@src/main", "-o", "app.wasm"])
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let bytes = fs::read(cwd.join("app.wasm")).unwrap();
    let mut runner = telora_run::Runner::load(&bytes, telora_run::Options::default()).unwrap();
    assert!(runner.initialize(&[]).unwrap().is_empty());

    let mut replies = Vec::new();
    for line in ["42", "null", "43", "{bad}", "44"] {
        let req = method_request(line);
        let reply: Value = serde_json::from_slice(&runner.request(req.as_bytes()).unwrap()).unwrap();
        replies.push(reply);
    }
    assert_eq!(replies[0]["ok"], 42);
    assert_eq!(replies[1]["error"], true);
    assert_eq!(replies[1]["diagnostics"][0]["message"], "missing input");
    let locs = replies[1]["diagnostics"][0]["locs"].as_array().unwrap();
    assert!(
        !locs.is_empty(),
        "the static failure rule still has a location"
    );
    assert!(locs.iter().any(|loc| loc["source"] == "<input>"
        && loc["start"]["line"] == 0
        && loc["end"]["line"] == 0));
    assert_eq!(replies[2]["ok"], 43);
    assert_eq!(replies[3]["error"], true);
    assert_eq!(replies[4]["ok"], 44);
}

#[test]
fn service_type_can_be_reexported_across_modules() {
    let cwd = service_fixture();
    fs::rename(cwd.join("src/main.telora"), cwd.join("src/provider.telora")).unwrap();
    fs::write(
        cwd.join("src/main.telora"),
        runtime_source("transform-reexport.telora"),
    )
    .unwrap();
    let output = telora(&cwd)
        .args(["check", "@src/main", "--only-types"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut command = telora(&cwd);
    command.args(["run", "@src/main"]);
    let output = input_command(command, method_request("42").as_bytes());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), 42);

    let output = telora(&cwd)
        .args(["build", "@src/main", "-o", "reexport.wasm"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let artifact = fs::read(cwd.join("reexport.wasm")).unwrap();
    let mut runner = telora_run::Runner::load(&artifact, telora_run::Options::default()).unwrap();
    assert!(runner.initialize(&[]).unwrap().is_empty());
    let response: Value =
        serde_json::from_slice(&runner.request(method_request("42").as_bytes()).unwrap()).unwrap();
    assert_eq!(response["ok"], 42);
}

#[test]
fn service_resets_after_request_resource_exhaustion() {
    let cwd = service_fixture();
    let output = telora(&cwd)
        .args(["build", "@src/main", "-o", "app.wasm"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(cwd.join("app.wasm")).unwrap();

    for (request_fuel, memory, input) in [
        (1u64, 64usize << 20, "\"loop\""),
        (1000u64, 8usize << 20, "\"grow\""),
    ] {
        let mut runner = telora_run::Runner::load(
            &bytes,
            telora_run::Options {
                request_fuel: Some(request_fuel),
                memory_limit: Some(memory),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(runner.initialize(&[]).unwrap().is_empty());

        let first: Value =
            serde_json::from_slice(&runner.request(method_request("42").as_bytes()).unwrap())
                .unwrap();
        assert_eq!(first["ok"], 42);

        let failed = runner
            .request(method_request(input).as_bytes())
            .unwrap_err();
        let reason = failed.to_string();
        if input == "\"loop\"" {
            assert!(reason.contains("fuel"), "{reason}");
        } else {
            assert!(
                reason.contains("memory")
                    || reason.contains("GC")
                    || reason.contains("allocation")
                    || reason.contains("fuel"),
                "unexpected grow trap reason: {reason}"
            );
        }

        let recovered: Value =
            serde_json::from_slice(&runner.request(method_request("43").as_bytes()).unwrap())
                .unwrap();
        assert_eq!(recovered["ok"], 43);
        let usage = runner.usage();
        assert_eq!(usage.fuel_limit, request_fuel * 1_000_000);
        assert_eq!(usage.memory_limit_bytes, memory);
    }
}

#[test]
fn request_fuel_limit_stops_loop_without_poisoning_next_request() {
    let cwd = service_fixture();
    let build = telora(&cwd)
        .args(["build", "@src/main", "-o", "app.wasm"])
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let bytes = fs::read(cwd.join("app.wasm")).unwrap();
    let mut runner = telora_run::Runner::load(
        &bytes,
        telora_run::Options {
            request_fuel: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(runner.initialize(&[]).unwrap().is_empty());

    let first: Value =
        serde_json::from_slice(&runner.request(method_request("42").as_bytes()).unwrap()).unwrap();
    assert_eq!(first["ok"], 42);

    let err = runner
        .request(method_request("\"loop\"").as_bytes())
        .unwrap_err()
        .to_string();
    assert!(err.contains("fuel"), "{err}");

    let next: Value =
        serde_json::from_slice(&runner.request(method_request("43").as_bytes()).unwrap()).unwrap();
    assert_eq!(next["ok"], 43);
}

#[test]
fn entry_validation_precedes_user_initialization_and_rejects_old_protocols() {
    let cwd = fixture();
    for (file, message) in [
        ("transform-no-impl.telora", "TransformService"),
        ("transform-value-entry.telora", "type"),
        (
            "transform-duplicate-source.telora",
            "duplicate service source",
        ),
        (
            "transform-init-failure.telora",
            "service initialization failed",
        ),
    ] {
        fs::write(cwd.join("src/main.telora"), runtime_source(file)).unwrap();
        let output = execute_value(&cwd, "run", "@src/main");
        assert!(!output.status.success(), "{file}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(message), "{file}: {error}");
        assert!(output.stdout.is_empty());
    }
    for command in ["eval-with", "ees"] {
        let output = telora(&cwd).arg(command).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
    }
}

#[test]
fn initialization_sources_are_separate_from_each_transform_input() {
    let cwd = fixture();
    fs::write(
        cwd.join("src/main.telora"),
        runtime_source("transform-input.telora"),
    )
    .unwrap();
    fs::write(cwd.join("src/base.json"), "{\"loaded\":true}").unwrap();
    fs::write(cwd.join("config.json"), "{\"prefix\":42}").unwrap();

    let build = telora(&cwd)
        .args(["build", "@src/main", "-o", "app.wasm"])
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let bytes = fs::read(cwd.join("app.wasm")).unwrap();
    let mut runner = telora_run::Runner::load(&bytes, telora_run::Options::default()).unwrap();
    let config = telora_run::SourceInput {
        name: "config".into(),
        format: 1,
        data: br#"{"prefix":42}"#.to_vec(),
    };
    assert!(runner.initialize(&[config]).unwrap().is_empty());

    let mut replies = Vec::new();
    for line in [
        "{\"answer\":1,\"endpoint\":\"localhost:42\"}",
        "{\"answer\":0,\"endpoint\":\"localhost:42\"}",
        "{\"answer\":2,\"endpoint\":\"localhost:42\"}",
    ] {
        let req = method_request(line);
        let reply: Value = serde_json::from_slice(&runner.request(req.as_bytes()).unwrap()).unwrap();
        replies.push(reply);
    }
    assert_eq!(
        replies[0]["ok"],
        serde_json::json!([{"prefix":42},{"loaded":true},{"answer":1,"endpoint":"localhost:42"}])
    );
    assert_eq!(replies[1]["error"], true);
    assert!(
        replies[1]["diagnostics"]
            .to_string()
            .contains("positive input required")
    );
    assert!(
        replies[1]["diagnostics"][0]["locs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|loc| loc["source"] == "<input>" && loc["start"]["line"] == 0)
    );
    assert_eq!(replies[2]["ok"][2]["answer"], 2);

    for extra in [
        vec![],
        vec!["--source", "other=config.json"],
        vec!["--source", "config=stdin+json://"],
    ] {
        let output = telora(&cwd)
            .args(["run", "@src/main"])
            .args(extra)
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
    fs::write(cwd.join("config.json"), "{bad}").unwrap();
    let output = telora(&cwd)
        .args(["run", "@src/main", "--source", "config=config.json"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("@service/config"), "{error}");
    assert!(!error.contains("config.json"), "{error}");
}

#[test]
fn build_phase_timings_are_opt_in_and_preserve_artifacts() {
    let cwd = service_fixture();
    let build = |report: bool| {
        let mut command = telora(&cwd);
        command.env_remove("TELORA_WASM_TIMINGS").args([
            "build",
            "@src/main",
            "-o",
            "timed.wasm",
        ]);
        if report {
            command.arg("--report-usage");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        (output, fs::read(cwd.join("timed.wasm")).unwrap())
    };
    let (plain, plain_bytes) = build(false);
    assert!(plain.stderr.is_empty());
    let (timed, timed_bytes) = build(true);
    assert_eq!(plain_bytes, timed_bytes);
    let diagnostics: Vec<Value> = String::from_utf8(timed.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let phases: Vec<&str> = diagnostics
        .iter()
        .filter(|d| d["schema"] == "telora.build.timing/v1")
        .map(|d| {
            assert_eq!(d["schema"], "telora.build.timing/v1");
            assert_eq!(d["code"], "build-phase-timing");
            assert_eq!(d["record"], "diagnostic");
            let phase = d["phase"].as_str().unwrap();
            let parent = if phase == "total" {
                Value::Null
            } else {
                serde_json::json!("total")
            };
            assert_eq!(d["parent_phase"], parent);
            assert!(d["elapsed_seconds"].as_f64().unwrap() >= 0.0);
            phase
        })
        .collect();
    assert_eq!(
        phases,
        vec![
            "frontend",
            "codegen_link",
            "data_bundle",
            "artifact_output",
            "total",
        ]
    );
    fs::remove_dir_all(cwd).unwrap();
}

#[test]
fn deferred_snapshot_and_staged_flags_preserve_existing_outputs() {
    let cwd = service_fixture();
    for mode in ["--snapshot", "--snapshot=full", "--staged", "--staged=full"] {
        fs::write(cwd.join("existing.wasm"), b"previous artifact").unwrap();
        let output = telora(&cwd)
            .args(["build", "@src/main", mode, "-o", "existing.wasm"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{mode}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("deferred"), "{mode}: {stderr}");
        assert_eq!(
            fs::read(cwd.join("existing.wasm")).unwrap(),
            b"previous artifact"
        );
    }
}

#[test]
fn standalone_artifact_preserves_type_identity_checks_and_memory_limits() {
    let cwd = fixture();
    fs::write(cwd.join("src/main.telora"), r#"
        use std::transform_service as service;
        use std::codec as codec;
        use std::value::{Value};
        def minimum: Int = 0;
        @check(fn(value) { if value > minimum { Ok(()) } else { Err(blame!("positive required", value)) } })
        type Id = struct(Int);
        def offsets: Array(Int) = [10, 20];
        def even: Fn(Int) -> Bool = fn(n) { if n == 0 { True } else { odd(n - 1) } };
        def odd: Fn(Int) -> Bool = fn(n) { if n == 0 { False } else { even(n - 1) } };
        type Model = struct { kind: Type, offset: Int, choices: Array(Fn(Int) -> Bool) };
        impl service::TransformService for Model {
            def init = fn(ctx) { {kind: Id.type, offset: offsets[1], choices: [even, odd]}.ty!(Self) };
            def transform = fn(self, input) {
                match codec::decode@[Id](input) {
                    Ok(id) => if self.kind == Id.type && self.choices[0](4) && self.choices[1](3) {
                        Value::Int(id.0 + self.offset)
                    } else { fail!("type identity or captured behavior changed") },
                    Err(_) => Value::False,
                }
            };
        };
        @service::ServiceCollection
        pub type MainService = struct { @service::ServiceCollection::slot("transform") model: Model };
    "#).unwrap();
    let output = telora(&cwd)
        .args(["build", "@src/main", "-o", "app.wasm"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(cwd.join("app.wasm")).unwrap();
    fs::remove_dir_all(cwd.join("src")).unwrap();

    let mut runner = telora_run::Runner::load(&bytes, telora_run::Options::default()).unwrap();
    assert!(runner.initialize(&[]).unwrap().is_empty());
    for (input, expected) in [
        ("1", serde_json::json!(21)),
        ("0", serde_json::json!(false)),
        ("null", serde_json::json!(false)),
        ("2", serde_json::json!(22)),
    ] {
        let response: Value =
            serde_json::from_slice(&runner.request(method_request(input).as_bytes()).unwrap())
                .unwrap();
        assert_eq!(response["error"], false, "{response}");
        assert_eq!(response["ok"], expected);
    }

    let mut overridden = telora_run::Runner::load(
        &bytes,
        telora_run::Options {
            memory_limit: Some(32 << 20),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(overridden.initialize(&[]).unwrap().is_empty());
    overridden.request(method_request("1").as_bytes()).unwrap();
    assert_eq!(overridden.usage().memory_limit_bytes, 32 << 20);
    assert!(
        telora_run::Runner::load(
            &bytes,
            telora_run::Options {
                memory_limit: Some(0),
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn build_sdk_cli_bundles_interface_and_executes_in_memory_without_sources() {
    let example_app = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/staged-query/app")
        .canonicalize()
        .unwrap();
    let out_dir = tempfile::TempDir::new().unwrap();
    let sdk_path = out_dir.path().join("staged-query-sdk.wasm");

    let output = telora(&example_app)
        .args(["build", "--sdk", "app", "-o", sdk_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "telora build --sdk failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let sdk_bytes = fs::read(&sdk_path).unwrap();
    assert!(
        !sdk_bytes
            .windows(b"row_matches_filters".len())
            .any(|w| w == b"row_matches_filters"),
        "private SDK runtime helper name leaked into sdk.wasm"
    );

    let mut host = telora_wasm_gc::sdk_host::SdkHost::load(&sdk_bytes).unwrap();
    let agent_src = r#"
use std::array as array;
use app::domain::{ DateTimeUtc, Table, UserId };
use app::query::{ from, filter_gt, take, project, execute };

type User = struct {
    id: UserId,
    name: String,
    age: Int,
    created_at: DateTimeUtc,
    secret_hash: String,
};

type Req = struct { min_age: Int };

pub def run: Fn(Req) -> Array((String, String, Int)) = fn(req) {
    let db: Array(User) = [
        { id: UserId("u1"), name: "Alice", age: 17, created_at: DateTimeUtc(100), secret_hash: "s1" },
        { id: UserId("u2"), name: "Bob", age: 25, created_at: DateTimeUtc(200), secret_hash: "s2" },
        { id: UserId("u3"), name: "Carol", age: 31, created_at: DateTimeUtc(300), secret_hash: "s3" },
    ];
    let Table(rows) = from(User)
        |> filter_gt\(_, "age", req.min_age)
        |> take\(_, 2)
        |> project\(_, ["id", "name", "created_at"])
        |> execute\(_, db);
    array::map(rows, fn(r) {
        let UserId(uid) = r.id;
        let DateTimeUtc(ts) = r.created_at;
        (uid, r.name, ts)
    })
};
"#;
    let outcome = host
        .eval_fn_json(
            "isolated_agent",
            agent_src,
            "run",
            &serde_json::json!({ "min_age": 20 }),
        )
        .unwrap();
    assert!(
        outcome.trap.is_none(),
        "trap={:?} diags={:?}",
        outcome.trap,
        outcome.diagnostics
    );
    assert_eq!(
        outcome.json,
        Some(serde_json::json!([["u2", "Bob", 200], ["u3", "Carol", 300]]))
    );
}

#[test]
fn build_sdk_cli_supports_in_sdk_warm_stage0_with_bundled_ontology() {
    let dir = tempfile::TempDir::new().unwrap();
    let onto_dir = dir.path().join("onto");
    let src_dir = onto_dir.join("src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        dir.path().join("telora-config.json"),
        r#"{
  "version": 1,
  "members": ["onto"],
  "runtime": {
    "initializationFuel": 200000,
    "requestFuel": 200000,
    "memoryLimit": 256
  }
}"#,
    )
    .unwrap();
    fs::write(
        onto_dir.join("telora-crate.json"),
        r#"{
  "name": "onto",
  "dependencies": [],
  "metaDependencies": []
}"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("onto_data.json"),
        r#"{"tables":{"orders":{"cols":["id","amount"],"rows":[{"id":"o1","amount":120},{"id":"o2","amount":40}]}}}"#,
    )
    .unwrap();
    fs::write(
        src_dir.join("lib.telora"),
        r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

data onto_data = import(json) "./onto_data.json";

def tables_map: Dict(Value) = match onto_data {
    Value::Object(root) => match dict::get(root, "tables") {
        Some(Value::Object(m)) => m,
        _ => {},
    },
    _ => {},
};

def infer_row: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(meta::TypeEvalArg::Value(Value::String(tname))) => match dict::get(tables_map, tname) {
            Some(_) => Ok(meta::TypeData::Record([("id", meta::TypeData::String), ("amount", meta::TypeData::Int)])),
            None => Err({ message: `unknown table '\{tname}'`, loc: array::get(input.arg_locs, 0) }),
        },
        _ => Err({ message: "RowType expects a table name", loc: Some(input.call_loc) }),
    }
};

def stage_fetch: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(arg) => match arg.const_val {
            Some(Value::String(tname)) => match dict::get(tables_map, tname) {
                Some(_) => Ok({
                    result_type: meta::TypeData::Array(meta::TypeData::Record([
                        ("id", meta::TypeData::String),
                        ("amount", meta::TypeData::Int),
                    ])),
                    plan: Value::String(tname),
                }),
                None => Err({ message: `fetch_table: unknown table '\{tname}'`, loc: array::get(input.arg_locs, 0) }),
            },
            _ => Err({ message: "fetch_table expects constant String", loc: array::get(input.arg_locs, 0) }),
        },
        None => Err({ message: "fetch_table requires 1 argument", loc: Some(input.call_loc) }),
    }
};

def fetch_rt: Fn(Value, Array(Value)) -> Value = fn(plan, _args) {
    match plan {
        Value::String(tname) => match dict::get(tables_map, tname) {
            Some(Value::Object(tbl)) => match dict::get(tbl, "rows") {
                Some(rs) => rs,
                None => Value::Array([]),
            },
            _ => Value::Array([]),
        },
        _ => Value::Array([]),
    }
};

@meta::type_fn(infer_row)
pub type RowType(Name) = meta::TypeFn;

@meta::staged_fn(stage_fetch, fetch_rt)
pub type fetch_table = meta::StagedFn;
"#,
    )
    .unwrap();

    let lock_out = telora(&onto_dir).arg("lock").output().unwrap();
    assert!(
        lock_out.status.success(),
        "telora lock failed: {}",
        String::from_utf8_lossy(&lock_out.stderr)
    );

    let sdk_path = dir.path().join("onto.sdk.wasm");
    let output = telora(&onto_dir)
        .args(["build", "--sdk", "onto", "-o", sdk_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "telora build --sdk onto failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let sdk_bytes = fs::read(&sdk_path).unwrap();
    let artifact = telora_wasm_gc::sdk::read_sdk_artifact(&sdk_bytes).unwrap();
    assert!(artifact.stage0_wasms.is_empty());
    assert_eq!(artifact.meta.stage0_entries.len(), 2);
    assert!(!sdk_bytes.windows(b"infer_row".len()).any(|w| w == b"infer_row"));
    assert!(!sdk_bytes.windows(b"fetch_rt".len()).any(|w| w == b"fetch_rt"));

    let mut host = telora_wasm_gc::sdk_host::SdkHost::load(&sdk_bytes).unwrap();
    let ok = host.check_source(
        "agent",
        "use std::array as array;\nuse onto::{ RowType, fetch_table };\ntype OrderRow = RowType(\"orders\");\npub def f: Fn(OrderRow) -> Int = fn(r) { array::length(fetch_table(\"orders\")) + r.amount };\n",
    );
    assert!(ok.success, "diags={:?}", ok.diagnostics);

    let out = host
        .eval_fn_json(
            "agent_run",
            "use std::array as array;\nuse onto::{ RowType, fetch_table };\ntype OrderRow = RowType(\"orders\");\npub def f: Fn(OrderRow) -> (Int, String) = fn(r) { let rs = fetch_table(\"orders\"); (r.amount + array::length(rs), rs[0].id) };\n",
            "f",
            &serde_json::json!({ "id": "x", "amount": 5 }),
        )
        .unwrap();
    assert!(out.trap.is_none(), "trap={:?} diags={:?}", out.trap, out.diagnostics);
    assert_eq!(out.json, Some(serde_json::json!([7, "o1"])));
}

#[test]
fn build_sdk_cli_statically_links_ontology_auto_impl_into_single_model_wasm() {
    let dir = tempfile::TempDir::new().unwrap();
    let meta_src = dir.path().join("onto_meta/src");
    let onto_src = dir.path().join("onto/src");
    let model_src = dir.path().join("model_foo/src");
    fs::create_dir_all(&meta_src).unwrap();
    fs::create_dir_all(&onto_src).unwrap();
    fs::create_dir_all(&model_src).unwrap();

    fs::write(
        dir.path().join("telora-config.json"),
        r#"{"version":1,"members":["onto_meta","onto","model_foo"],"runtime":{"initializationFuel":200000,"requestFuel":200000,"memoryLimit":256}}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("onto_meta/telora-crate.json"),
        r#"{"name":"onto_meta","dependencies":[],"metaDependencies":[]}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("onto/telora-crate.json"),
        r#"{"name":"onto","dependencies":[],"metaDependencies":["onto_meta"]}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("model_foo/telora-crate.json"),
        r#"{"name":"model_foo","dependencies":["onto"],"metaDependencies":[]}"#,
    )
    .unwrap();

    fs::write(
        meta_src.join("lib.telora"),
        r#"
use std::array as array;
use std::meta as meta;

def expand_dim: Fn(meta::AutoImplInput) -> Result(meta::AutoImplOutput, meta::Diagnostic) = fn(input) {
    let empty_sym: meta::Sym = { module: "", name: "" };
    let wires = array::map(input.target.variants, fn(v) { quote!($(v.name)) });
    let expr = meta::Expr::RecordLit((empty_sym, [("name", quote!($(input.target.sym.name))), ("wires", meta::Expr::ArrayLit(wires))]));
    let bounds: Array(meta::ImplBound) = [];
    Ok({ bounds, methods: [{ name: "spec", body: meta::Expr::Lambda(([], expr)) }] })
};
pub use self::{ expand_dim };
"#,
    )
    .unwrap();

    fs::write(onto_src.join("lib.telora"), "pub mod o;\n").unwrap();
    fs::write(
        onto_src.join("o.telora"),
        r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

pub type DateTimeUtc = struct(Int);
@meta::indexed
pub type Query = struct(Value);

type DimSpec = struct { name: String, wires: Array(String) };

@meta::auto_impl("onto_meta/lib:expand_dim")
@meta::auto_impl_params(meta::ParamMode::None)
trait DimMeta {
    decl spec: Fn() -> DimSpec;
};

def build_dim_index: Fn(Array(DimSpec)) -> Dict(Array(String)) = fn(specs) {
    dict::from_pairs(array::map(specs, fn(s) { (s.name, s.wires) }))
};

def stage_check_dim: Fn(Dict(Array(String)), meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(idx, input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(d_arg), Some(v_arg)) => match (d_arg.const_val, v_arg.const_val) {
            (Some(Value::String(d)), Some(Value::String(v))) => match dict::get(idx, d) {
                Some(wires) => if array::any(wires, fn(w) { w == v }) {
                    Ok({ result_type: meta::TypeData::Named({ name: "Query", type_args: [], index: meta::TypeIndex::Unindexed }), plan: Value::String(v) })
                } else {
                    Err({ message: `invalid value '\{v}' for '\{d}'`, loc: array::get(input.arg_locs, 1) })
                },
                None => Err({ message: `unknown dim '\{d}'`, loc: array::get(input.arg_locs, 0) }),
            },
            _ => Err({ message: "dim_query expects constant Strings", loc: Some(input.call_loc) }),
        },
        _ => Err({ message: "dim_query expects 2 arguments", loc: Some(input.call_loc) }),
    }
};

def dim_rt: Fn(Value, Array(Value)) -> Value = fn(plan, _args) { plan };

pub use self::{ DimSpec, DimMeta, build_dim_index, stage_check_dim, dim_rt };
"#,
    )
    .unwrap();

    fs::write(
        model_src.join("lib.telora"),
        r#"
use std::meta as meta;
use std::value::{ Value };
use onto::o as o;

@o::DimMeta
type Color = enum { Red, Blue };

def dims: Dict(Array(String)) = o::build_dim_index([o::DimMeta(Color).spec()]);

def stage_color: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) =
    fn(input) { o::stage_check_dim(dims, input) };
def color_rt: Fn(Value, Array(Value)) -> Value = o::dim_rt;

@meta::staged_fn(stage_color, color_rt, { Query: o::Query })
pub type dim_query = meta::StagedFn;

pub use onto::o::{ DateTimeUtc, Query };
"#,
    )
    .unwrap();

    let lock = telora(&dir.path().join("model_foo")).arg("lock").output().unwrap();
    assert!(lock.status.success(), "lock: {}", String::from_utf8_lossy(&lock.stderr));

    let out_wasm = dir.path().join("model_foo.wasm");
    let build = telora(&dir.path().join("model_foo"))
        .args(["build", "--sdk", "model_foo", "-o", out_wasm.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(build.status.success(), "build: {}", String::from_utf8_lossy(&build.stderr));

    let bytes = fs::read(&out_wasm).unwrap();
    let art = telora_wasm_gc::sdk::read_sdk_artifact(&bytes).unwrap();
    assert!(art.stage0_wasms.is_empty());
    assert!(!bytes.windows(b"onto_meta".len()).any(|w| w == b"onto_meta"));

    let mut host = telora_wasm_gc::sdk_host::SdkHost::load(&bytes).unwrap();
    let bad = host.check_source(
        "agent",
        "use model_foo::{ dim_query };\npub def q: Unit = { let _ = dim_query(\"Color\", \"Green\"); () };\n",
    );
    assert!(!bad.success);
    assert!(bad.diagnostics.iter().any(|d| d.contains("invalid value 'Green'")));

    let out = host
        .eval_export(
            "agent_ok",
            "use model_foo::{ DateTimeUtc, Query, dim_query };\npub def q: (Query, DateTimeUtc) = (dim_query(\"Color\", \"Red\"), DateTimeUtc(7));\n",
            "q",
        )
        .unwrap();
    assert!(out.trap.is_none(), "trap={:?} diags={:?}", out.trap, out.diagnostics);
}

#[test]
fn auto_impl_partial_disk_cache_hit_and_miss_do_not_collide_aliases() {
    let dir = tempfile::TempDir::new().unwrap();
    let meta_src = dir.path().join("onto_meta/src");
    let onto_src = dir.path().join("onto/src");
    let model_src = dir.path().join("model_foo/src");
    fs::create_dir_all(&meta_src).unwrap();
    fs::create_dir_all(&onto_src).unwrap();
    fs::create_dir_all(&model_src).unwrap();

    fs::write(
        dir.path().join("telora-config.json"),
        r#"{"version":1,"members":["onto_meta","onto","model_foo"],"runtime":{"initializationFuel":200000,"requestFuel":200000,"memoryLimit":256}}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("onto_meta/telora-crate.json"),
        r#"{"name":"onto_meta","dependencies":[],"metaDependencies":[]}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("onto/telora-crate.json"),
        r#"{"name":"onto","dependencies":[],"metaDependencies":["onto_meta"]}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("model_foo/telora-crate.json"),
        r#"{"name":"model_foo","dependencies":["onto"],"metaDependencies":[]}"#,
    )
    .unwrap();

    fs::write(
        meta_src.join("lib.telora"),
        r#"
use std::array as array;
use std::meta as meta;

def expand_dim: Fn(meta::AutoImplInput) -> Result(meta::AutoImplOutput, meta::Diagnostic) = fn(input) {
    let empty_sym: meta::Sym = { module: "", name: "" };
    let wires = array::map(input.target.variants, fn(v) { quote!($(v.name)) });
    let expr = meta::Expr::RecordLit((empty_sym, [("name", quote!($(input.target.sym.name))), ("wires", meta::Expr::ArrayLit(wires))]));
    let bounds: Array(meta::ImplBound) = [];
    Ok({ bounds, methods: [{ name: "spec", body: meta::Expr::Lambda(([], expr)) }] })
};
pub use self::{ expand_dim };
"#,
    )
    .unwrap();

    fs::write(onto_src.join("lib.telora"), "pub mod o;\n").unwrap();
    fs::write(
        onto_src.join("o.telora"),
        r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

@meta::indexed
pub type Query = struct(Value);

type DimSpec = struct { name: String, wires: Array(String) };

@meta::auto_impl("onto_meta/lib:expand_dim")
@meta::auto_impl_params(meta::ParamMode::None)
trait DimMeta {
    decl spec: Fn() -> DimSpec;
};

def build_dim_index: Fn(Array(DimSpec)) -> Dict(Array(String)) = fn(specs) {
    dict::from_pairs(array::map(specs, fn(s) { (s.name, s.wires) }))
};

def stage_check_dim: Fn(Dict(Array(String)), meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(idx, input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(d_arg), Some(v_arg)) => match (d_arg.const_val, v_arg.const_val) {
            (Some(Value::String(d)), Some(Value::String(v))) => match dict::get(idx, d) {
                Some(wires) => if array::any(wires, fn(w) { w == v }) {
                    Ok({ result_type: meta::TypeData::Named({ name: "Query", type_args: [], index: meta::TypeIndex::Unindexed }), plan: Value::String(v) })
                } else {
                    Err({ message: `invalid value '\{v}' for '\{d}'`, loc: array::get(input.arg_locs, 1) })
                },
                None => Err({ message: `unknown dim '\{d}'`, loc: array::get(input.arg_locs, 0) }),
            },
            _ => Err({ message: "dim_query expects constant Strings", loc: Some(input.call_loc) }),
        },
        _ => Err({ message: "dim_query expects 2 arguments", loc: Some(input.call_loc) }),
    }
};

def dim_rt: Fn(Value, Array(Value)) -> Value = fn(plan, _args) { plan };

pub use self::{ DimSpec, DimMeta, build_dim_index, stage_check_dim, dim_rt };
"#,
    )
    .unwrap();

    let model_lib = |size_variants: &str| {
        format!(
            r#"
use std::meta as meta;
use std::value::{{ Value }};
use onto::o as o;

@o::DimMeta
type Color = enum {{ Red, Blue }};

@o::DimMeta
type Size = enum {{ {size_variants} }};

def dims: Dict(Array(String)) = o::build_dim_index([o::DimMeta(Color).spec(), o::DimMeta(Size).spec()]);

def stage_dim: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) =
    fn(input) {{ o::stage_check_dim(dims, input) }};
def dim_rt: Fn(Value, Array(Value)) -> Value = o::dim_rt;

@meta::staged_fn(stage_dim, dim_rt, {{ Query: o::Query }})
pub type dim_query = meta::StagedFn;

pub use onto::o::{{ Query }};
"#
        )
    };

    fs::write(model_src.join("lib.telora"), model_lib("Small, Large")).unwrap();

    let lock = telora(&dir.path().join("model_foo")).arg("lock").output().unwrap();
    assert!(lock.status.success(), "lock: {}", String::from_utf8_lossy(&lock.stderr));

    let out_wasm = dir.path().join("model_foo.wasm");
    let build1 = telora(&dir.path().join("model_foo"))
        .args(["build", "--sdk", "model_foo", "-o", out_wasm.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(build1.status.success(), "build1: {}", String::from_utf8_lossy(&build1.stderr));

    // Modify only Size so Color hits the on-disk auto_impl cache while Size misses.
    fs::write(model_src.join("lib.telora"), model_lib("Small, Medium, Large")).unwrap();

    let build2 = telora(&dir.path().join("model_foo"))
        .args(["build", "--sdk", "model_foo", "-o", out_wasm.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        build2.status.success(),
        "build2 after partial cache hit/miss failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build2.stdout),
        String::from_utf8_lossy(&build2.stderr)
    );

    let bytes = fs::read(&out_wasm).unwrap();
    let mut host = telora_wasm_gc::sdk_host::SdkHost::load(&bytes).unwrap();
    let out = host
        .eval_export(
            "agent_ok",
            "use model_foo::{ Query, dim_query };\npub def q: (Query, Query) = (dim_query(\"Color\", \"Red\"), dim_query(\"Size\", \"Medium\"));\n",
            "q",
        )
        .unwrap();
    assert!(out.trap.is_none(), "trap={:?} diags={:?}", out.trap, out.diagnostics);
}
