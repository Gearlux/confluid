//! Integration tests for Pass-1 dual-spelling YAML composition (`!class:`/`!partial:`/`!lazy:`/
//! `!ref:`/`!scope:`/`!notscope:` vs `_target_`/`_partial_`/`_ref_`/`_scope_`/`_notscope_`),
//! YAML `<<:` merge chains, P10/P16/P4a/P4b/PA21/PA28 refusals, and quoted marker strings.

use std::sync::Arc;

use confluid::{
    configurable, load, load_with, ConfluidError, LoadOptions, Shared, Stage, Value, ValueMapExt,
};

#[configurable]
#[derive(Debug)]
pub struct BoxNode {
    #[confluid(default = "default".to_string())]
    pub label: String,
    #[confluid(default = 1)]
    pub count: i64,
}

#[test]
fn both_spellings_produce_identical_settled_and_live_graphs() {
    let tagged = r#"
proto: !class:BoxNode(label=shared,count=7)
first: !ref:proto
second: !ref:proto
deferred: !partial:BoxNode
  label: later
"#;
    let plain = r#"
proto:
  _target_: BoxNode
  label: shared
  count: 7
first:
  _ref_: proto
second:
  _ref_: proto
deferred:
  _target_: BoxNode
  _partial_: true
  label: later
"#;

    let s_tag = load_with(tagged, &LoadOptions::default().until(Stage::Settled)).unwrap();
    let s_pln = load_with(plain, &LoadOptions::default().until(Stage::Settled)).unwrap();
    assert_eq!(s_tag, s_pln);

    let live = load(plain).unwrap();
    let p1: Shared<BoxNode> = live.get_typed("first").unwrap();
    let p2: Shared<BoxNode> = live.get_typed("second").unwrap();
    assert!(
        Arc::ptr_eq(&p1, &p2),
        "references must share one live instance"
    );
    assert_eq!(p1.read().unwrap().label, "shared");
    assert_eq!(p1.read().unwrap().count, 7);

    // Deferred `!partial:` / `_partial_: true` stays a TargetMarker at Stage::Objects!
    let map = live.as_map().unwrap();
    match map.get_str("deferred").unwrap() {
        Value::Target(m) => assert!(m.read().unwrap().partial),
        other => panic!("expected deferred TargetMarker, got {other:?}"),
    }
}

#[test]
fn merge_key_inherits_reserved_target_and_refuses_tagged_anchor() {
    let valid_merge = r#"
base: &base
  _target_: BoxNode
  label: anchored
  count: 3
derived:
  <<: *base
  count: 9
"#;
    let doc = load(valid_merge).unwrap();
    let b: Shared<BoxNode> = doc.get_typed("base").unwrap();
    let d: Shared<BoxNode> = doc.get_typed("derived").unwrap();
    assert!(
        !Arc::ptr_eq(&b, &d),
        "<<: builds a second independent instance"
    );
    assert_eq!(b.read().unwrap().count, 3);
    assert_eq!(d.read().unwrap().label, "anchored");
    assert_eq!(d.read().unwrap().count, 9);

    let tagged_merge = r#"
base: &base !class:BoxNode
  label: tagged
derived:
  <<: *base
  count: 9
"#;
    let err = load(tagged_merge).unwrap_err();
    assert!(
        err.to_string().contains("merges a node tagged"),
        "unexpected error: {err}"
    );
}

#[test]
fn conditional_list_items_and_anchored_scope_conditions() {
    let yaml = r#"
train_ops:
  - always
  - - &extra_cond
      _scope_: {extra: }
    - aug_a
    - aug_b
eval_ops:
  - - *extra_cond
    - normalize
"#;
    let inactive = load(yaml).unwrap();
    assert_eq!(
        inactive.get_typed::<Vec<String>>("train_ops").unwrap(),
        vec!["always"]
    );
    assert!(inactive
        .get_typed::<Vec<String>>("eval_ops")
        .unwrap()
        .is_empty());

    let active = load_with(yaml, &LoadOptions::default().scopes(["extra"])).unwrap();
    assert_eq!(
        active.get_typed::<Vec<String>>("train_ops").unwrap(),
        vec!["always", "aug_a", "aug_b"]
    );
    assert_eq!(
        active.get_typed::<Vec<String>>("eval_ops").unwrap(),
        vec!["normalize"]
    );

    // P4a: extra key beside `_scope_` in conditional list condition is refused.
    let bad_list = "ops:\n  - - _scope_: {extra: }\n      note: stray\n    - item\n";
    let err = load_with(bad_list, &LoadOptions::default().scopes(["extra"])).unwrap_err();
    assert!(
        err.to_string().contains("condition and carries only"),
        "{err}"
    );
}

#[test]
fn malformed_markers_and_duplicate_keys_are_refused_with_locations() {
    let cases: &[(&str, &str)] = &[
        ("a: 1\na: 2\n", "duplicate key"),
        ("x: {_clone_: a}", "_clone_ was removed"),
        ("x: !clone:a", "!clone: was removed"),
        ("x: ${clone:a}", "${clone:...} was removed"),
        (
            "x: {_target_: BoxNode, _ref_: y}",
            "Conflicting reserved keys",
        ),
        ("x: {_partial_: true, count: 1}", "_partial_ needs _target_"),
        (
            "p: {_target_: BoxNode}\nx: {_ref_: p, _partial_: true}",
            "_partial_ only modifies _target_",
        ),
        (
            "x:\n  _scope_: {mode: fast}\n  _partial_: true\n  a: 1",
            "_partial_ only modifies _target_",
        ),
        ("x: {_scope_: {extra: yes}}", "YAML boolean"),
        ("x: {_scope_: {ver: 0.10}}", "YAML float"),
        ("model._target_: BoxNode", "inside a DOTTED key"),
        ("a..b: 1", "EMPTY dotted segment"),
        (
            "x: !class:BoxNode(label=a, count=2)",
            "malformed inline kwargs",
        ),
        (
            "x: !class:BoxNode\n  _target_: BoxNode",
            "carries the reserved key",
        ),
        (
            "x: \"!class:BoxNode(count=2)\"",
            "written as a quoted STRING",
        ),
    ];

    for (doc, needle) in cases {
        let err = load(*doc).expect_err(&format!("expected error for:\n{doc}"));
        assert!(
            matches!(err, ConfluidError::Configuration { .. }),
            "expected Configuration error for {doc:?}, got {err:?}"
        );
        assert!(
            err.to_string().contains(needle),
            "expected {needle:?} in error for {doc:?}, got: {err}"
        );
    }

    // Ordinary string starting with `!` (not a marker prefix) passes untouched!
    let bang = load("greeting: \"!hello world\"").unwrap();
    assert_eq!(
        bang.get_typed::<String>("greeting").unwrap(),
        "!hello world"
    );
}

/// A slot marked `mandatory` that has a default.
#[configurable]
#[derive(Debug)]
pub struct WiredLater {
    #[confluid(mandatory, default = 3)]
    pub size: i64,
    #[confluid(mandatory)]
    pub name: String,
}

// Python: tests/test_io_contract.py::test_mandatory_typed_alias_unions_fluid_and_accepts_fluid_default —
// `Mandatory[T] = d` marks the slot required for editors and builds with `d` when left out; a
// mandatory slot without a default is still refused.
#[test]
fn a_mandatory_slot_left_out_builds_with_its_default() {
    let live = load("built: !class:WiredLater {name: x}\n").unwrap();
    let built: Shared<WiredLater> = live.get_typed("built").unwrap();
    assert_eq!(built.read().unwrap().size, 3);
    let refused = load("built: !class:WiredLater {}\n")
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("mandatory parameter 'name' must be explicitly supplied for 'WiredLater'"),
        "{refused}"
    );
}
