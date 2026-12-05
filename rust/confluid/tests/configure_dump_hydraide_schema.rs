//! Integration tests for `configure()`, `ConfigurationReport::explain`, `dump()` / `dump_key()`,
//! `register_dump_spelling`, `hydraide` (`emit`, `check`, CLI binary), validation modes & §28
//! accepted strings, `schema_of` / `sanitize_schema` (§39), `instance_paths` (§34),
//! `document_notes` (§35), and `load_workspace_env`.

#[cfg(feature = "cli")]
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use indexmap::IndexMap;
use serde_json::json;

use confluid::hydraide::{check, emit};
use confluid::{
    collect_report, configurable, configure, configure_named, document_notes_from_str, dump,
    dump_key, dump_with, instance_paths, load, new_shared, register_dump_spelling, reset_policy,
    sanitize_schema, schema_of, set_policy, ConfigureOptions, DumpOptions, Partial, Shared, Value,
};

static POLICY_LOCK: Mutex<()> = Mutex::new(());
static GETTER_RAN: AtomicBool = AtomicBool::new(false);

#[configurable(solidify = Self::on_solidify)]
#[derive(Debug)]
pub struct ModelCfg {
    /// Number of transformer layers.
    #[confluid(default = 6, ge = 1.0, le = 128.0)]
    pub layers: i64,
    /// Dropout probability.
    #[confluid(default = 0.1, ge = 0.0, lt = 1.0)]
    pub dropout: f64,
    /// Per-stage widths.
    #[confluid(default = vec![64, 128])]
    pub widths: Vec<i64>,
    #[confluid(default = false)]
    pub use_flash: bool,
    #[confluid(skip)]
    pub solidified: usize,
}

#[configurable]
impl ModelCfg {
    fn on_solidify(&mut self) -> Result<(), confluid::ConfluidError> {
        self.solidified += 1;
        Ok(())
    }

    #[output]
    pub fn dangerous_output(&self) -> i64 {
        GETTER_RAN.store(true, Ordering::SeqCst);
        self.layers * 10
    }
}

#[configurable]
#[derive(Debug)]
pub struct ExperimentCfg {
    #[confluid(default = "exp1".to_string())]
    pub run_name: String,
    pub model: Shared<ModelCfg>,
    pub backup_model: Shared<ModelCfg>,
    pub lazy_model: Partial<Shared<ModelCfg>>,
}

#[configurable]
#[derive(Debug)]
pub struct CustomSpelledBox {
    #[confluid(default = 5)]
    pub code: i64,
}

#[test]
fn configure_mutates_in_place_without_running_outputs_and_explains_contests() {
    GETTER_RAN.store(false, Ordering::SeqCst);
    let shared_model = new_shared(ModelCfg::new_default());
    let exp = new_shared(ExperimentCfg {
        run_name: "baseline".to_string(),
        model: shared_model.clone(),
        backup_model: shared_model.clone(),
        lazy_model: Partial::named("ModelCfg"),
    });

    // BC13: bare `lazy_model.layers: 48` on positional `exp` is refused as ambiguous!
    assert!(configure(&exp, "lazy_model.layers: 48\n").is_err());

    let overlay = r#"
dropout: 0.2
ModelCfg:
  dropout: 0.35
  layers: 24
ExperimentCfg.lazy_model.layers: 48
unused_knob: 999
"#;
    let report = configure(&exp, overlay).unwrap();
    assert!(
        !GETTER_RAN.load(Ordering::SeqCst),
        "configure() must never invoke #[output] getters"
    );
    assert_eq!(shared_model.read().unwrap().layers, 24);
    assert_eq!(shared_model.read().unwrap().dropout, 0.35);
    assert_eq!(shared_model.read().unwrap().solidified, 1);
    assert_eq!(report.unused(), vec!["unused_knob".to_string()]);

    let explanation = report.explain("dropout", None);
    assert!(
        explanation.contains("beaten — earlier in the document"),
        "{explanation}"
    );
    assert!(explanation.contains("0.35"), "{explanation}");

    // Deferred `lazy_model` was tuned in place without building until `flow()`!
    let built_lazy = exp.read().unwrap().lazy_model.flow().unwrap();
    assert_eq!(built_lazy.read().unwrap().layers, 48);
    assert_eq!(built_lazy.read().unwrap().dropout, 0.35);

    // Named `configure_named`: `exp.model.layers: 12` addresses `exp` by name!
    let mut named = IndexMap::new();
    named.insert(
        "exp".to_string(),
        Value::Object(confluid::shared_to_object(&exp)),
    );
    let rep2 = configure_named(
        &named,
        "exp.model.layers: 12\n",
        &ConfigureOptions::default(),
    )
    .unwrap();
    assert!(rep2.unused().is_empty());
    assert_eq!(shared_model.read().unwrap().layers, 12);

    // `collect_report` aggregates across `load` and `configure`:
    let (_, combined) = collect_report(|| {
        let _ = load("m: !class:ModelCfg\nlayers: 8\n").unwrap();
    });
    assert!(!combined.applied.is_empty());
}

#[configurable]
#[derive(Debug)]
pub struct ReadSource {
    #[confluid(default = String::new())]
    pub root: String,
}

#[test]
fn a_top_level_key_a_reference_or_a_placeholder_reads_is_used() {
    for (document, root) in [
        (
            "data_dir: /a\nsrc: !class:ReadSource\n  root: !ref:data_dir\n",
            "/a",
        ),
        (
            "paths:\n  root: /a\nsrc: !class:ReadSource\n  root: !ref:paths.root\n",
            "/a",
        ),
        (
            "paths:\n  root: /a\nsrc: !class:ReadSource\n  root: ${paths.root}/x\n",
            "/a/x",
        ),
    ] {
        let (tree, report) = collect_report(|| load(format!("{document}ghost: 9\n")).unwrap());
        let src: Shared<ReadSource> = tree.get_typed("src").unwrap();
        assert_eq!(src.read().unwrap().root, root, "{document}");
        assert_eq!(report.unused(), vec!["ghost".to_string()], "{document}");
    }
    // A key nothing reads stays unused; so does one a nearer key of the same name answered for.
    for (document, unused) in [
        ("data_dir: /a\nsrc: !class:ReadSource\n  root: /b\n", vec!["data_dir"]),
        (
            "data_dir: /a\ngroup:\n  data_dir: /near\n  src: !class:ReadSource\n    root: !ref:data_dir\n",
            vec!["data_dir"],
        ),
        (
            "paths:\n  root: /a\nsettings:\n  paths:\n    root: /near\n  where: ${paths.root}\n",
            vec!["paths", "settings"],
        ),
    ] {
        let (_, report) = collect_report(|| load(document).unwrap());
        assert_eq!(report.unused(), unused, "{document}");
    }
    // `configure()` counts a key its own placeholder reads.
    let model = new_shared(ModelCfg {
        layers: 6,
        dropout: 0.1,
        widths: vec![],
        use_flash: false,
        solidified: 0,
    });
    let report = configure(&model, "hp:\n  layers: 9\nlayers: ${hp.layers}\n").unwrap();
    assert_eq!(model.read().unwrap().layers, 9);
    assert!(report.unused().is_empty(), "{:?}", report.unused());
}

#[test]
fn dump_round_trip_dump_key_anchors_and_custom_spelling() {
    let shared_model = new_shared(ModelCfg {
        layers: 16,
        dropout: 0.25,
        widths: vec![32, 64],
        use_flash: true,
        solidified: 0,
    });
    let exp = new_shared(ExperimentCfg {
        run_name: "price_$100".to_string(),
        model: shared_model.clone(),
        backup_model: shared_model.clone(),
        lazy_model: Partial::named("ModelCfg"),
    });

    let yaml = dump(&exp);
    // Shared model uses an anchor (`&id001` / `*id001`) and `$` is escaped as `$$`!
    assert!(yaml.contains("&id001"), "expected YAML anchor in:\n{yaml}");
    assert!(yaml.contains("*id001"), "expected YAML alias in:\n{yaml}");
    assert!(
        yaml.contains("price_$$100"),
        "expected escaped $$ in:\n{yaml}"
    );

    // Round-trip `load(dump(&exp))` rebuilds identical values and shared identity!
    let reloaded: Shared<ExperimentCfg> = load(&yaml).unwrap().into_typed().unwrap();
    let rg = reloaded.read().unwrap();
    assert_eq!(rg.run_name, "price_$100");
    assert!(std::sync::Arc::ptr_eq(&rg.model, &rg.backup_model));
    assert_eq!(rg.model.read().unwrap().layers, 16);

    // §38: `dump_key` distinguishes one shared object in two slots from two equal independent objects!
    let distinct_model = new_shared(ModelCfg {
        layers: 16,
        dropout: 0.25,
        widths: vec![32, 64],
        use_flash: true,
        solidified: 0,
    });
    let exp_unshared = new_shared(ExperimentCfg {
        run_name: "price_$100".to_string(),
        model: shared_model,
        backup_model: distinct_model,
        lazy_model: Partial::named("ModelCfg"),
    });
    assert_ne!(dump_key(&exp, false), dump_key(&exp_unshared, false));

    // `dump_with(defaults=true)` spells unstated defaults on unbuilt markers!
    let raw_marker = confluid::load_with(
        "m: !partial:ModelCfg\n  layers: 10\n",
        &confluid::LoadOptions::default().until(confluid::Stage::Settled),
    )
    .unwrap();
    let with_defs = dump_with(&raw_marker, &DumpOptions::default().defaults(true));
    assert!(with_defs.contains("dropout: 0.1"), "{with_defs}");

    // §23: `register_dump_spelling` overrides dump output while keeping `configure()` live.
    register_dump_spelling::<CustomSpelledBox, _>(|b| {
        Some(Value::Str(format!("spelled:{}", b.code)))
    });
    let cbox = new_shared(CustomSpelledBox { code: 77 });
    assert_eq!(dump(&cbox).trim(), "spelled:77");
    let reloaded_spelled = load(format!("x: {}\n", dump(&cbox).trim())).unwrap();
    assert_eq!(
        reloaded_spelled.get_typed::<String>("x").unwrap(),
        "spelled:77"
    );
    confluid::clear_dump_spellings();
}

#[test]
fn hydraide_emit_idempotence_bc4_survival_and_cli_exit_codes() {
    let tag_doc = r#"
shared_m: !class:ModelCfg
  layers: 4
a: !ref:shared_m
b: !ref:shared_m
layers: 12
shared_m.layers: 32
"#;
    let plain_doc = r#"
shared_m:
  _target_: ModelCfg
  layers: 4
a:
  _ref_: shared_m
b:
  _ref_: shared_m
layers: 12
shared_m.layers: 32
"#;

    let e_tag = emit(tag_doc).unwrap();
    let e_pln = emit(plain_doc).unwrap();
    assert_eq!(e_tag, e_pln, "both spellings must emit byte-identical YAML");
    assert_eq!(
        emit(&e_tag).unwrap(),
        e_tag,
        "emit(emit(x)) == emit(x) must hold"
    );

    // Reloading emitted YAML preserves BC4 dotted precedence (`layers == 32`)!
    let reloaded = load(&e_tag).unwrap();
    let a: Shared<ModelCfg> = reloaded.get_typed("a").unwrap();
    assert_eq!(a.read().unwrap().layers, 32);

    // Check file & CLI binary exit codes (`0` clean, `1` stale diff, `2` missing file).
    let dir = tempfile::tempdir().unwrap();
    let resolved_file = dir.path().join("resolved.yaml");
    let stale_file = dir.path().join("stale.yaml");
    std::fs::write(&resolved_file, &e_tag).unwrap();
    std::fs::write(&stale_file, tag_doc).unwrap();

    assert!(check(&resolved_file).unwrap().is_none());
    assert!(check(&stale_file).unwrap().is_some());

    // Test the standalone `hydraide` CLI binary on a self-contained scoped/dotted YAML document:
    #[cfg(feature = "cli")]
    {
        let cli_stale = dir.path().join("cli_stale.yaml");
        let cli_clean = dir.path().join("cli_clean.yaml");
        std::fs::write(
            &cli_stale,
            "train.lr: 0.05\nfast: !scope:fast\n  epochs: 2\n",
        )
        .unwrap();

        let bin = env!("CARGO_BIN_EXE_hydraide");
        let emit_status = Command::new(bin)
            .args([
                "emit",
                cli_stale.to_str().unwrap(),
                "--scope",
                "fast",
                "-o",
                cli_clean.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert_eq!(emit_status.code(), Some(0));

        let ok_status = Command::new(bin)
            .arg("check")
            .arg(&cli_clean)
            .status()
            .unwrap();
        assert_eq!(ok_status.code(), Some(0));

        let stale_out = Command::new(bin)
            .args(["check", cli_stale.to_str().unwrap(), "--scope", "fast"])
            .output()
            .unwrap();
        assert_eq!(stale_out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&stale_out.stdout).contains("---"));

        // Unresolvable class in `hydraide` CLI prints one error line on stderr and exits 1:
        let bad_target_out = Command::new(bin)
            .arg("check")
            .arg(&resolved_file)
            .output()
            .unwrap();
        assert_eq!(bad_target_out.status.code(), Some(1));

        let miss_status = Command::new(bin)
            .arg("emit")
            .arg(dir.path().join("does_not_exist.yaml"))
            .status()
            .unwrap();
        assert_eq!(miss_status.code(), Some(2));

        let comp_out = Command::new(bin)
            .arg("completion")
            .arg("zsh")
            .output()
            .unwrap();
        assert_eq!(comp_out.status.code(), Some(0));
        let comp_str = String::from_utf8_lossy(&comp_out.stdout);
        assert!(comp_str.starts_with("case $- in *i*) ;; *) return ;; esac\n"));
    }
}

#[test]
fn validation_modes_and_section_28_accepted_strings() {
    let _guard = POLICY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_policy();

    // Typo in `set_policy` raises `ValidationMode` error!
    assert!(set_policy(Some("strcit"), None, None).is_err());

    // §28: strings accepted for numbers/bools coerce at any container depth under `strict`/`warn`!
    let coerced: Shared<ModelCfg> = load(
        r#"
_target_: ModelCfg
layers: "16"
dropout: "0.25"
widths: ["32", "64", "128"]
use_flash: "true"
"#,
    )
    .unwrap()
    .into_typed()
    .unwrap();
    {
        let cg = coerced.read().unwrap();
        assert_eq!(cg.layers, 16);
        assert_eq!(cg.dropout, 0.25);
        assert_eq!(cg.widths, vec![32, 64, 128]);
        assert!(cg.use_flash);
    }

    // Strict mode rejects out-of-range `layers: 0` (`ge = 1.0`).
    assert!(load("_target_: ModelCfg\nlayers: 0\n").is_err());

    // Warn mode logs warning and keeps `layers: 0`.
    set_policy(None, Some("warn"), None).unwrap();
    let warned: Shared<ModelCfg> = load("_target_: ModelCfg\nlayers: 0\n")
        .unwrap()
        .into_typed()
        .unwrap();
    assert_eq!(warned.read().unwrap().layers, 0);

    // Off mode disables §28 string coercion (`"16"` is NOT coerced to `i64`).
    set_policy(None, Some("off"), None).unwrap();
    assert!(load("_target_: ModelCfg\nlayers: \"16\"\n").is_err());

    reset_policy();
}

#[test]
fn schema_sanitize_section_39_instance_paths_notes_and_env() {
    let raw_schema = schema_of::<ExperimentCfg>();
    assert!(raw_schema.get("$defs").is_some());

    // `ExperimentCfg` references `ModelCfg` THREE times (`model`, `backup_model`, `lazy_model`):
    // §39 requires `ModelCfg` to be written in full ONCE and replaced by stand-ins on later uses!
    let clean = sanitize_schema(&raw_schema);
    assert!(clean.get("$defs").is_none());
    let props = clean["properties"].as_object().unwrap();
    assert!(
        props["model"].get("properties").is_some(),
        "first occurrence written in full"
    );
    assert!(
        props["backup_model"].get("properties").is_none(),
        "second occurrence must be a stand-in"
    );
    assert!(props["backup_model"]["description"]
        .as_str()
        .unwrap()
        .contains("written out in full where it first appears"));

    // Nullable `anyOf` collapse check:
    let nullable_in = json!({
        "type": "object",
        "properties": {
            "tag": { "anyOf": [{"type": "string", "format": "path"}, {"type": "null"}] }
        }
    });
    let nullable_out = sanitize_schema(&nullable_in);
    assert_eq!(nullable_out["properties"]["tag"]["type"], "string");
    assert_eq!(nullable_out["properties"]["tag"]["nullable"], true);
    assert!(nullable_out["properties"]["tag"].get("format").is_none());

    // §34: `instance_paths` emits dotted segments (`widths.0`, `widths.1`) that resolve under lookup!
    let m = new_shared(ModelCfg::new_default());
    let paths = instance_paths(&m);
    assert_eq!(paths.get("widths.0"), Some(&Value::Int(64)));
    assert_eq!(paths.get("widths.1"), Some(&Value::Int(128)));

    // §35: `document_notes` extracts comments, ignores section rules, records feeds & scopes!
    let annotated_yaml = r#"
# ==== Training Knobs ====
# Base learning rate
# for all optimizers.
lr: 0.01

batch_size: 32 # Samples per step
               # across workers

fast: !scope:fast # Quick smoke run
  batch_size: 4

opt: !class:AdamOpt
  lr: !ref:lr
"#;
    let notes = document_notes_from_str(annotated_yaml).unwrap();
    assert_eq!(notes.keys.len(), 3);
    assert_eq!(notes.keys[0].name, "lr");
    assert_eq!(
        notes.keys[0].comment,
        "Base learning rate for all optimizers."
    );
    assert_eq!(
        notes.keys[0].feeds,
        vec![("AdamOpt".to_string(), "lr".to_string())]
    );
    assert_eq!(notes.keys[1].name, "batch_size");
    assert_eq!(notes.keys[1].comment, "Samples per step across workers");
    assert_eq!(notes.scopes.len(), 1);
    assert_eq!(notes.scopes[0].activation, "fast");
    assert_eq!(notes.scopes[0].comment, "Quick smoke run");

    // `env` feature: `load_workspace_env` walks upward to `.env` and validates `require_paths` (PA29).
    #[cfg(feature = "env")]
    {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("datasets");
        let sub_dir = dir.path().join("nested/work");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(
            dir.path().join(".env"),
            format!("CF_WS_DATA={}\n", data_dir.display()),
        )
        .unwrap();
        let env_map =
            confluid::load_workspace_env(Some(&sub_dir), &[], &["CF_WS_DATA"], true).unwrap();
        assert_eq!(env_map["CF_WS_DATA"], data_dir.display().to_string());
    }
}
