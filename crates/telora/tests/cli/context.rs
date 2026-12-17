use super::*;

#[test]
fn run_selector_uses_the_manifest_discovery_start() {
    let cwd = fixture();
    let other = fixture();
    fs::write(
        other.join("src/app.telora"),
        runtime_source("bytes-literal.telora"),
    )
    .unwrap();
    refresh_fixture_workspace(&other);
    let run = input_command(
        {
            let mut command = telora(&cwd);
            command.args(["-C", other.to_str().unwrap(), "run", "@src/app"]);
            command
        },
        br#"{"method":"transform","input":null}"#,
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let value: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert!(value.as_array().unwrap().iter().all(|v| v == true));
}

#[test]
fn check_and_query_context_select_the_manifest_discovery_start() {
    let cwd = fixture();
    let other = fixture();
    fs::write(
        other.join("src/lib.telora"),
        "type Answer = Int; pub use self::{Answer};",
    )
    .unwrap();
    refresh_fixture_workspace(&other);

    let check = telora(&cwd)
        .args(["-C", other.to_str().unwrap(), "check", "@src/lib"])
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );

    let show = telora(&cwd)
        .args([
            "-C",
            other.to_str().unwrap(),
            "query",
            "exports",
            "@src/lib",
        ])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let records = jsonl(&show.stdout);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["name"], "Answer");

    let postfix = telora(&cwd)
        .args(["check", "@src/lib", "-C", other.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!postfix.status.success());
    assert!(String::from_utf8_lossy(&postfix.stderr).contains("unexpected argument '-C'"));

    let duplicate = telora(&cwd)
        .args([
            "-C",
            cwd.to_str().unwrap(),
            "-C",
            other.to_str().unwrap(),
            "check",
            "@src/lib",
        ])
        .output()
        .unwrap();
    assert!(!duplicate.status.success());
}
