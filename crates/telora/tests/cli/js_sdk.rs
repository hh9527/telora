use super::*;

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

#[test]
fn plan_telora_compiles_to_js_via_model_wasm_and_runs_in_node() {
    let example_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/plan-js")
        .canonicalize()
        .unwrap();
    let dir = tempfile::TempDir::new().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::copy(
        example_root.join("telora-config.json"),
        ws.join("telora-config.json"),
    )
    .unwrap();
    fs::copy(
        example_root.join("telora-lock.json"),
        ws.join("telora-lock.json"),
    )
    .unwrap();
    copy_dir_recursive(&example_root.join("onto_meta"), &ws.join("onto_meta"));
    copy_dir_recursive(&example_root.join("onto"), &ws.join("onto"));
    copy_dir_recursive(&example_root.join("model_foo"), &ws.join("model_foo"));

    let sdk_path = dir.path().join("model.wasm");
    let build = telora(&ws.join("model_foo"))
        .args(["build", "--sdk", "model_foo", "-o", sdk_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "build --sdk model_foo failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let plan_telora = example_root.join("plan.telora");
    let plan_js = dir.path().join("plan.mjs");
    let compile = Command::new(env!("CARGO_BIN_EXE_telora"))
        .args([
            "compile-js",
            "--sdk",
            sdk_path.to_str().unwrap(),
            plan_telora.to_str().unwrap(),
            "-o",
            plan_js.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "compile-js failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let js_source = fs::read_to_string(&plan_js).unwrap();
    assert!(
        js_source.len() < 32_768,
        "unexpectedly large plan.mjs: {} bytes",
        js_source.len()
    );
    assert!(js_source.contains("\"init\""));
    assert!(js_source.contains("\"paginate\""));

    let run_js = example_root.join("run.mjs");
    let node_out = Command::new("node")
        .env("TELORA_BIN", env!("CARGO_BIN_EXE_telora"))
        .args([
            run_js.to_str().unwrap(),
            sdk_path.to_str().unwrap(),
            plan_js.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        node_out.status.success(),
        "node run.mjs failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&node_out.stdout),
        String::from_utf8_lossy(&node_out.stderr),
    );
    let parsed: Value = serde_json::from_slice(&node_out.stdout).expect("parse node JSON output");
    assert_eq!(parsed["sdk"]["crate_name"], serde_json::json!("model_foo"));
    assert_eq!(
        parsed["page1"],
        serde_json::json!({
            "page": 1,
            "page_size": 2,
            "total": 3,
            "items": [
                { "id": "o1", "amount": 120, "created_at": 1000 },
                { "id": "o3", "amount": 450, "created_at": 3000 },
            ]
        })
    );
    assert_eq!(
        parsed["page2"],
        serde_json::json!({
            "page": 2,
            "page_size": 2,
            "total": 3,
            "items": [
                { "id": "o4", "amount": 600, "created_at": 4000 },
            ]
        })
    );
    assert_eq!(
        parsed["hotHighValueIds"],
        serde_json::json!(["o3", "o4"])
    );

    // Stage 0 plugin inside model.wasm rejects invalid dimension values at JS compile time.
    let bad_plan = dir.path().join("bad_plan.telora");
    fs::write(
        &bad_plan,
        r#"
use model_foo::{ Table, from_dataset, filter_dim, execute };
pub def broken: Array(String) = {
    let Table(rows) = from_dataset("orders") |> filter_dim\(_, "status", "nonexistent") |> execute\(_);
    []
};
"#,
    )
    .unwrap();
    let bad_compile = Command::new(env!("CARGO_BIN_EXE_telora"))
        .args([
            "compile-js",
            "--sdk",
            sdk_path.to_str().unwrap(),
            bad_plan.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!bad_compile.status.success());
    let bad_err = String::from_utf8_lossy(&bad_compile.stderr);
    assert!(
        bad_err.contains("unknown dimension value 'nonexistent'"),
        "expected Stage 0 dimension diagnostic, got: {bad_err}"
    );
}
