use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

#[test]
fn crate_names_are_source_identifiers() {
    for name in ["ontology", "dog_model", "model2", "a_b2", "issue_191"] {
        assert!(validate_crate_name(name).is_ok(), "{name}");
    }
    for name in [
        "dog-model",
        "Dog_model",
        "_model",
        "model_",
        "a__b",
        "2model",
    ] {
        assert!(validate_crate_name(name).is_err(), "{name}");
    }
}

#[test]
fn compiler_and_runtime_config_are_validated_and_do_not_enter_the_lock() {
    let root = fixture();
    let before = WorkspaceSpec::discover(&root)
        .unwrap()
        .generate_lock(&BTreeMap::new())
        .unwrap();
    let base = serde_json::json!({"version":1,"members":["app","model"]});
    for (section, options, expected) in [
        (
            "compiler",
            serde_json::json!({"maxTypeDepth":0}),
            "compiler.maxTypeDepth",
        ),
        (
            "compiler",
            serde_json::json!({"maxTupleItems":0}),
            "compiler.maxTupleItems",
        ),
        (
            "compiler",
            serde_json::json!({"maxTypeArguments":0}),
            "compiler.maxTypeArguments",
        ),
        (
            "compiler",
            serde_json::json!({"max_type_depth":32}),
            "unknown field",
        ),
        (
            "compiler",
            serde_json::json!({"maxTypeDepth":1.5}),
            "invalid type",
        ),
        ("runtime", serde_json::json!({"fuel":0}), "unknown field"),
        (
            "runtime",
            serde_json::json!({"initializationFuel":0}),
            "runtime.initializationFuel",
        ),
        (
            "runtime",
            serde_json::json!({"requestFuel":0}),
            "runtime.requestFuel",
        ),
        (
            "runtime",
            serde_json::json!({"requestFuel":20_000_000_000_000u64}),
            "runtime.requestFuel",
        ),
        (
            "runtime",
            serde_json::json!({"memoryLimit":0}),
            "runtime.memoryLimit",
        ),
        (
            "runtime",
            serde_json::json!({"memoryLimit":1u64 << 44}),
            "runtime.memoryLimit",
        ),
        (
            "runtime",
            serde_json::json!({"memory_limit":64}),
            "unknown field",
        ),
    ] {
        let mut config = base.clone();
        config[section] = options;
        fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
        let error = WorkspaceSpec::discover(&root).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
    let mut config = base;
    config["compiler"] = serde_json::json!({"maxTypeDepth":512});
    config["runtime"] = serde_json::json!({"requestFuel":200,"memoryLimit":64});
    fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
    let spec = WorkspaceSpec::discover(&root).unwrap();
    assert_eq!(before, spec.generate_lock(&BTreeMap::new()).unwrap());
    let workspace = spec.resolve_workspace_only().unwrap();
    assert_eq!(workspace.compiler_options().max_type_depth, 512);
    assert_eq!(workspace.compiler_options().max_tuple_items, 1024);
    assert_eq!(
        workspace.runtime_options().limits().unwrap(),
        (5_000_000_000, 200_000_000, 64 << 20)
    );
    let serialized = serde_json::to_value(spec.config()).unwrap();
    assert_eq!(serialized["compiler"]["maxTypeDepth"], 512);
    assert_eq!(serialized["runtime"]["memoryLimit"], 64);
    fs::remove_dir_all(root).unwrap();
}

fn fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "telora-package-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(root.join("app/src/bin")).unwrap();
    fs::create_dir_all(root.join("model/src")).unwrap();
    fs::write(
        root.join("app/src/lib.telora"),
        "mod model; pub use self::{ model };",
    )
    .unwrap();
    fs::write(root.join("app/src/model.telora"), "pub def value: Int = 1;").unwrap();
    fs::write(root.join("app/src/bin/main.telora"), "0").unwrap();
    fs::write(root.join("model/src/lib.telora"), "pub def value: Int = 1;").unwrap();
    fs::write(
        root.join(CONFIG_FILE),
        r#"{"version":1,"members":["app","model"]}"#,
    )
    .unwrap();
    fs::write(
        root.join("app").join(CRATE_FILE),
        r#"{"name":"app","dependencies":["model"]}"#,
    )
    .unwrap();
    fs::write(
        root.join("model").join(CRATE_FILE),
        r#"{"name":"model","dependencies":[]}"#,
    )
    .unwrap();
    fs::write(
        root.join(LOCK_FILE),
        r#"{"version":1,"packages":{"app":{"source":{"workspace":"app"},"dependencies":["model"]},"model":{"source":{"workspace":"model"},"dependencies":[]}}}"#,
    )
    .unwrap();
    root
}

#[test]
fn discovers_workspace_and_fixed_crate_roots() {
    let root = fixture();
    let spec = WorkspaceSpec::discover(&root.join("app/src/../src")).unwrap();
    let workspace = spec.resolve_workspace_only().unwrap();
    assert_eq!(
        workspace
            .crate_for_path(&root.join("app/src/../src"))
            .unwrap(),
        "app"
    );
    assert_eq!(
        workspace
            .crate_for_path(&root.join("app/src/new.telora"))
            .unwrap(),
        "app"
    );
    let module = workspace
        .discover_module("app", "app/model")
        .unwrap()
        .unwrap();
    assert_eq!(module.logical_path, Path::new("model"));
    assert_eq!(module.format, ModuleFormat::Telora);
    assert!(workspace.module("app", "@src/missing").is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn registers_only_the_fixed_root_before_cst_driven_discovery() {
    let root = std::env::temp_dir().join(format!(
        "telora-declared-modules-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(root.join("src/query")).unwrap();
    fs::write(root.join(CRATE_FILE), r#"{"name":"app","dependencies":[]}"#).unwrap();
    fs::write(root.join("src/lib.telora"), "mod query;").unwrap();
    fs::write(root.join("src/query.telora"), "mod parser;").unwrap();
    fs::write(root.join("src/query/parser.telora"), "pub def x = 1;").unwrap();
    fs::write(root.join("src/unmounted.telora"), "pub def x = 2;").unwrap();

    let package = read_crate(&root).unwrap();
    assert_eq!(
        package
            .modules
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["@src/lib"]
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_the_removed_manifest_module_catalog() {
    let root = fixture();
    fs::write(
        root.join("app").join(CRATE_FILE),
        r#"{"name":"app","modules":["@src/missing"],"dependencies":["model"]}"#,
    )
    .unwrap();
    let error = WorkspaceSpec::discover(&root).unwrap_err().to_string();
    assert!(error.contains("unknown field `modules`"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_source_and_member_name_collisions() {
    let root = fixture();
    fs::write(
        root.join(CONFIG_FILE),
        r#"{"version":1,"members":["app","model"],"sources":{"model":{"tarball":"https://example.test/model.tar.gz"}}}"#,
    )
    .unwrap();
    let error = WorkspaceSpec::discover(&root).unwrap_err().to_string();
    assert!(error.contains("both a workspace member and a remote source"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ignores_files_absent_from_the_declared_module_tree() {
    let root = fixture();
    fs::write(root.join("app/src/extra.telora"), "pub def extra: Int = 1;").unwrap();
    let workspace = WorkspaceSpec::discover(&root)
        .unwrap()
        .resolve_workspace_only()
        .unwrap();
    assert!(workspace.module("app", "@src/extra").is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn generates_and_atomically_writes_the_complete_workspace_lock() {
    let root = fixture();
    fs::create_dir(root.join("members")).unwrap();
    fs::rename(root.join("app"), root.join("members/app")).unwrap();
    fs::write(
        root.join(CONFIG_FILE),
        r#"{"version":1,"members":["members/app","model"]}"#,
    )
    .unwrap();
    fs::remove_file(root.join(LOCK_FILE)).unwrap();
    let spec = WorkspaceSpec::discover(&root).unwrap();
    let lock = spec.generate_lock(&BTreeMap::new()).unwrap();
    assert_eq!(lock.packages.keys().collect::<Vec<_>>(), ["app", "model"]);
    spec.write_lock(&lock).unwrap();
    assert_eq!(spec.validate_existing_lock().unwrap(), lock);
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join(LOCK_FILE)).unwrap()).unwrap();
    assert_eq!(
        json["packages"]["app"]["source"]["workspace"],
        "members/app"
    );
    assert_eq!(json["packages"]["model"]["source"]["workspace"], "model");
    assert!(
        fs::read_to_string(root.join(LOCK_FILE))
            .unwrap()
            .ends_with('\n')
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_stale_extra_and_noncanonical_lock_state() {
    let root = fixture();
    let mut lock: WorkspaceLock = read_json(&root.join(LOCK_FILE)).unwrap();
    lock.packages.get_mut("app").unwrap().dependencies.clear();
    fs::write(root.join(LOCK_FILE), serde_json::to_vec(&lock).unwrap()).unwrap();
    let spec = WorkspaceSpec::discover(&root).unwrap();
    let error = spec.validate_existing_lock().unwrap_err().to_string();
    assert!(error.contains("does not match"), "{error}");
    assert!(error.contains("telora lock"), "{error}");

    let mut lock = spec.generate_lock(&BTreeMap::new()).unwrap();
    lock.packages.get_mut("app").unwrap().dependencies = vec!["z".into(), "a".into()];
    fs::write(root.join(LOCK_FILE), serde_json::to_vec(&lock).unwrap()).unwrap();
    let error = spec.validate_existing_lock().unwrap_err().to_string();
    assert!(error.contains("must be sorted"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn accepts_one_common_directory_in_an_imos_install_root() {
    let root = fixture();
    let install = root.join("install");
    fs::create_dir_all(install.join("package/src")).unwrap();
    fs::write(install.join("package/src/lib.telora"), "pub def value = 1;").unwrap();
    fs::write(
        install.join("package/telora-crate.json"),
        r#"{"name":"remote","dependencies":[]}"#,
    )
    .unwrap();
    assert_eq!(
        installed_crate_root(&install).unwrap(),
        fs::canonicalize(install.join("package")).unwrap()
    );
    fs::create_dir_all(install.join("other")).unwrap();
    fs::write(
        install.join("other/telora-crate.json"),
        r#"{"name":"other","modules":[],"dependencies":[]}"#,
    )
    .unwrap();
    assert!(installed_crate_root(&install).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn imos_plan_is_deterministic_and_domain_scoped() {
    let root = fixture();
    fs::write(
        root.join(CONFIG_FILE),
        r#"{"version":1,"members":["app","model"],"sources":{"remote":{"tarball":"https://example.test/remote.tar.gz"}}}"#,
    )
    .unwrap();
    let spec = WorkspaceSpec::discover(&root).unwrap();
    let first = spec.imos_plan("remote").unwrap();
    let second = spec.imos_plan("remote").unwrap();
    assert_eq!(first, second);
    assert_eq!(first["version"], 1);
    assert_eq!(first["items"][0]["kind"]["archive"], "TarGzip");
    assert_eq!(first["items"][0]["kind"]["strip"], 0);
    assert!(first["key"].as_str().unwrap().len() <= 64);
    assert!(first["name"].as_str().unwrap().len() <= 64);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn meta_dependencies_are_locked_validated_and_isolated_from_stage1_deps() {
    let root = fixture();
    fs::create_dir_all(root.join("plugin/src")).unwrap();
    fs::write(
        root.join("plugin/telora-crate.json"),
        r#"{"name":"plugin","dependencies":[]}"#,
    )
    .unwrap();
    fs::write(
        root.join("plugin/src/lib.telora"),
        "pub def marker: Int = 1;",
    )
    .unwrap();
    fs::write(
        root.join(CONFIG_FILE),
        r#"{"version":1,"members":["app","model","plugin"]}"#,
    )
    .unwrap();
    let spec = WorkspaceSpec::discover(&root).unwrap();
    let lock = spec.generate_lock(&BTreeMap::new()).unwrap();
    spec.write_lock(&lock).unwrap();

    fs::write(
        root.join("app/telora-crate.json"),
        r#"{"name":"app","dependencies":["model"],"metaDependencies":["plugin"]}"#,
    )
    .unwrap();

    let spec = WorkspaceSpec::discover(&root).unwrap();
    // Stale lock missing metaDependencies must be rejected.
    let stale = spec.validate_existing_lock().unwrap_err().to_string();
    assert!(stale.contains("does not match"), "{stale}");

    let lock = spec.generate_lock(&BTreeMap::new()).unwrap();
    assert_eq!(lock.packages["app"].meta_dependencies, vec!["plugin"]);
    spec.write_lock(&lock).unwrap();

    let resolved = spec.resolve_workspace_only().unwrap();
    assert!(resolved.declares_dependency("app", "model"));
    assert!(!resolved.declares_dependency("app", "plugin"));
    assert!(resolved.declares_meta_dependency("app", "plugin"));
    let meta_deps: Vec<_> = resolved
        .meta_dependencies("app")
        .unwrap()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(meta_deps, vec!["plugin"]);
    assert!(resolved.crate_root("plugin").is_some());

    // Combined dependency + metaDependency cycle is rejected.
    fs::write(
        root.join("plugin/telora-crate.json"),
        r#"{"name":"plugin","dependencies":["app"]}"#,
    )
    .unwrap();
    let spec = WorkspaceSpec::discover(&root).unwrap();
    let cycle = spec.generate_lock(&BTreeMap::new()).unwrap_err().to_string();
    assert!(cycle.contains("cycle"), "{cycle}");

    fs::remove_dir_all(root).unwrap();
}
