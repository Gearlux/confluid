//! Integration tests for Passes 3–6: scopes (SR16, `default_scopes`, `scope_aliases`,
//! `DeclaredScopes`, undeclared bare scopes), alternating deferred includes, `texts=` held files,
//! `pkg://` package references, and single-pass `${...}` / `$VAR` / `$$` interpolation.

use std::fs;
use std::sync::Mutex;

use confluid::{
    default_scopes, discover_boolean_scopes, discover_dimension_values, discover_dimensions, load,
    load_with, load_with_paths, ConfluidError, LoadOptions, Stage,
};

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn scopes_default_scopes_aliases_and_sr16_refusals() {
    let yaml = r#"
default_scopes:
  - backend=cpu

scope_aliases:
  fast_dev:
    - debug
    - profile

lr: 0.01

gpu_cfg: !scope:backend=gpu
  lr: 0.1
  workers: 8

cpu_cfg: !scope:backend=cpu
  workers: 2

dbg_cfg: !scope:debug
  log_every: 1

prod_cfg: !notscope:debug
  log_every: 100
"#;

    let raw = load_with(yaml, &LoadOptions::default().until(Stage::Raw)).unwrap();
    let dims = discover_dimension_values(&raw);
    assert_eq!(
        dims["backend"].iter().cloned().collect::<Vec<_>>(),
        vec!["cpu", "gpu"]
    );
    assert!(discover_dimensions(&raw).contains("backend"));
    assert!(discover_boolean_scopes(&raw).contains("debug"));
    assert_eq!(default_scopes(&raw).unwrap()["backend"], "cpu");

    // Default scope (`backend=cpu`) + `!notscope:debug` active when no scopes given.
    let def_doc = load(yaml).unwrap();
    assert_eq!(def_doc.get_typed::<i64>("workers").unwrap(), 2);
    assert_eq!(def_doc.get_typed::<i64>("log_every").unwrap(), 100);

    // Override `backend=gpu` and expand alias `fast_dev` -> `debug`.
    let gpu_doc = load_with(
        yaml,
        &LoadOptions::default().scopes(["backend=gpu", "fast_dev"]),
    )
    .unwrap();
    assert_eq!(gpu_doc.get_typed::<f64>("lr").unwrap(), 0.1);
    assert_eq!(gpu_doc.get_typed::<i64>("workers").unwrap(), 8);
    assert_eq!(gpu_doc.get_typed::<i64>("log_every").unwrap(), 1);

    // SR16: call syntax `backend(gpu)` is refused!
    let err = load_with(yaml, &LoadOptions::default().scopes(["backend(gpu)"])).unwrap_err();
    assert!(matches!(err, ConfluidError::Scope { .. }));

    // Undeclared keyed value is refused.
    let err2 = load_with(yaml, &LoadOptions::default().scopes(["backend=tpu"])).unwrap_err();
    assert!(
        err2.to_string().contains("No scope block matches"),
        "{err2}"
    );

    // Undeclared bare scope is refused (§1 amendment).
    let err3 = load_with(yaml, &LoadOptions::default().scopes(["nonexistent_flag"])).unwrap_err();
    assert!(
        err3.to_string().contains("No scope block declares"),
        "{err3}"
    );
}

#[test]
fn alternating_deferred_includes_and_held_texts() {
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.yaml");
    let gpu_inc = dir.path().join("gpu_overlay.yaml");
    let missing_inc = dir.path().join("never_opened.yaml");

    let main_yaml = format!(
        r#"
epochs: 10
when_gpu: !scope:gpu
  include: {}
when_tpu: !scope:tpu
  include: {}
"#,
        gpu_inc.file_name().unwrap().to_string_lossy(),
        missing_inc.file_name().unwrap().to_string_lossy(),
    );

    // Neither `main.yaml` nor `gpu_overlay.yaml` is written to disk — supplied via `texts=`!
    let opts_inactive = LoadOptions::default().texts([
        (main_path.clone(), main_yaml.clone()),
        (gpu_inc.clone(), "epochs: 50\nbatch_size: 128\n".to_string()),
    ]);
    let doc_inactive = load_with(&main_path, &opts_inactive).unwrap();
    assert_eq!(doc_inactive.get_typed::<i64>("epochs").unwrap(), 10);

    // Activate `gpu`: deferred include inside `!scope:gpu` opens from `texts=` and `never_opened.yaml` stays unopened!
    let opts_gpu = LoadOptions::default().scopes(["gpu"]).texts([
        (main_path.clone(), main_yaml),
        (gpu_inc.clone(), "epochs: 50\nbatch_size: 128\n".to_string()),
    ]);
    let (doc_gpu, paths) = load_with_paths(&main_path, &opts_gpu).unwrap();
    assert_eq!(doc_gpu.get_typed::<i64>("epochs").unwrap(), 50);
    assert_eq!(doc_gpu.get_typed::<i64>("batch_size").unwrap(), 128);
    assert_eq!(paths.len(), 2);

    // Circular include is caught with full chain.
    let a_path = dir.path().join("a.yaml");
    let b_path = dir.path().join("b.yaml");
    fs::write(&a_path, "include: b.yaml\nx: 1\n").unwrap();
    fs::write(&b_path, "include: a.yaml\ny: 2\n").unwrap();
    let circ_err = load(&a_path).unwrap_err();
    assert!(matches!(circ_err, ConfluidError::CircularInclude { .. }));
    assert!(circ_err.to_string().contains("->"));
}

#[test]
fn pkg_scheme_resolves_named_distribution_only_and_refuses_traversal() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let alpha_dir = dir.path().join("my-alpha");
    let alpha_5g_dir = dir.path().join("my-alpha-5g");
    fs::create_dir_all(alpha_dir.join("config")).unwrap();
    fs::create_dir_all(alpha_5g_dir.join("config")).unwrap();
    fs::write(alpha_dir.join("config/base.yaml"), "rate: 125\n").unwrap();
    fs::write(alpha_5g_dir.join("config/only_5g.yaml"), "rate: 500\n").unwrap();

    unsafe {
        std::env::set_var("CONFLUID_PKG_PATH", dir.path());
    }

    let doc = load("include: pkg://My_Alpha/config/base.yaml\nscale: 2\n").unwrap();
    assert_eq!(doc.get_typed::<i64>("rate").unwrap(), 125);
    assert_eq!(doc.get_typed::<i64>("scale").unwrap(), 2);

    // Prefix neighbour `my-alpha-5g` must NEVER satisfy `pkg://my-alpha/config/only_5g.yaml`!
    let miss = load("include: pkg://my-alpha/config/only_5g.yaml\n").unwrap_err();
    assert!(matches!(miss, ConfluidError::ConfigFileNotFound { .. }));

    // `..` traversal is refused with ConfigurationError.
    let trav = load("include: pkg://my-alpha/../secret.yaml\n").unwrap_err();
    assert!(matches!(trav, ConfluidError::Configuration { .. }));

    unsafe {
        std::env::remove_var("CONFLUID_PKG_PATH");
    }
}

#[test]
fn single_pass_interpolation_nested_fallbacks_and_dollar_escape() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        std::env::set_var("CF_TEST_ROOT", "/mnt/data");
        std::env::remove_var("CF_UNSET_VAR");
    }

    let yaml = r#"
train:
  dataset: cifar10
  version: 3
items:
  - alpha
  - beta
which: 1
path: "${CF_TEST_ROOT}/${train.dataset}/v${train.version}"
fallback_port: "${CF_UNSET_VAR:8080}"
nested_fb: "${env:CF_UNSET_VAR,${CF_TEST_ROOT}/runs}"
picked: "${items[which]}"
literal_dollar: "echo $$HOME and $${train.dataset}"
bare_env: "$CF_TEST_ROOT/raw"
"#;

    // At `Stage::Document`, `$$` stays opaque `$$` so a second pass is idempotent!
    let doc_stage = load_with(yaml, &LoadOptions::default().until(Stage::Document)).unwrap();
    assert_eq!(
        doc_stage.get_typed::<String>("literal_dollar").unwrap(),
        "echo $$HOME and $${train.dataset}"
    );

    // At `Stage::Objects`, `collapse_escapes` turns `$$` into literal `$`!
    let live = load(yaml).unwrap();
    assert_eq!(
        live.get_typed::<String>("path").unwrap(),
        "/mnt/data/cifar10/v3"
    );
    assert_eq!(live.get_typed::<i64>("fallback_port").unwrap(), 8080);
    assert_eq!(
        live.get_typed::<String>("nested_fb").unwrap(),
        "/mnt/data/runs"
    );
    assert_eq!(live.get_typed::<String>("picked").unwrap(), "beta");
    assert_eq!(
        live.get_typed::<String>("bare_env").unwrap(),
        "/mnt/data/raw"
    );
    assert_eq!(
        live.get_typed::<String>("literal_dollar").unwrap(),
        "echo $HOME and ${train.dataset}"
    );
}

/// `${here}` is the folder of the file it is written in (docs/architecture.md §46, `tests/test_here.py`).
#[test]
fn here_is_the_folder_of_the_file_it_is_written_in() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("confluid_here_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("shared")).unwrap();
    fs::create_dir_all(dir.join("my$SHOP")).unwrap();
    let dir = fs::canonicalize(dir).unwrap(); // a file is read by its real path, symlinks followed
    fs::write(dir.join("shared/part.yaml"), "part: ${here:x}\n").unwrap();
    let file = dir.join("my$SHOP/flow.yaml");
    fs::write(
        &file,
        "include: ../shared/part.yaml\non: !scope:debug\n  own: ${here}\n\
         up: ${here:../data/x}/y\nout: ${env:CONFLUID_HERE_UNSET,${here:../runs}}\n",
    )
    .unwrap();
    let at = |path: &str| dir.join(path).display().to_string().replace('$', "$$");

    let raw = load_with(
        file.clone(),
        &LoadOptions::default().until(Stage::Raw).scopes(["debug"]),
    )
    .unwrap();
    assert_eq!(raw.get_typed::<String>("up").unwrap(), at("data/x/y"));

    let doc = load_with(
        file.clone(),
        &LoadOptions::default()
            .until(Stage::Document)
            .scopes(["debug"]),
    )
    .unwrap();
    assert_eq!(doc.get_typed::<String>("part").unwrap(), at("shared/x"));
    assert_eq!(doc.get_typed::<String>("own").unwrap(), at("my$SHOP"));
    assert_eq!(doc.get_typed::<String>("up").unwrap(), at("data/x/y"));
    assert_eq!(doc.get_typed::<String>("out").unwrap(), at("runs"));

    fs::write(&file, "a: ${here:/abs}\n").unwrap();
    let refused = load(file).unwrap_err().to_string();
    assert!(
        refused.contains("takes a path from the file's own folder"),
        "{refused}"
    );
    let refused = load("a: ${here:x}\n").unwrap_err().to_string();
    assert!(refused.contains("read from no file"), "{refused}");
    let _ = fs::remove_dir_all(&dir);
}
