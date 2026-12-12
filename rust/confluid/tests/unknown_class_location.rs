//! A class no crate registered is refused in Python's words, at the place Python names: the
//! marker's tag (or its anchor, written before the tag), never where its mapping starts.
//!
//! The Python twin is `tests/test_exceptions.py::test_unknown_class_names_the_yaml_file_and_line`;
//! each expected message below is what Python confluid answers for the same file.

use std::path::PathBuf;

use confluid::load;

/// The refusal of loading `text` as a file `name`, the folder's path left out.
fn refusal(name: &str, text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let file: PathBuf = dir.path().join(name);
    std::fs::write(&file, text).unwrap();
    let error = load(file.as_path()).expect_err("no class is registered under the name");
    // confluid names the file by its resolved path
    let folder = format!("{}/", dir.path().canonicalize().unwrap().display());
    error.to_string().replace(&folder, "")
}

#[test]
fn a_flow_style_marker_is_named_at_its_tag() {
    assert_eq!(
        refusal(
            "flow.yaml",
            "flow:\n  first:\n    op: !class:tests.Nowhere {}\n"
        ),
        "Cannot resolve class: tests.Nowhere at flow.yaml:3:9"
    );
}

#[test]
fn a_block_marker_is_named_at_its_tag_on_its_own_line() {
    assert_eq!(
        refusal(
            "block.yaml",
            "first: 1\ncontract: !class:tests.Nowhere\n  name: sum\n"
        ),
        "Cannot resolve class: tests.Nowhere at block.yaml:2:11"
    );
}

#[test]
fn a_scalar_marker_is_named_at_its_tag() {
    assert_eq!(
        refusal("scalar.yaml", "x: !class:tests.Nowhere\n"),
        "Cannot resolve class: tests.Nowhere at scalar.yaml:1:4"
    );
}

#[test]
fn an_anchored_marker_is_named_at_its_anchor() {
    assert_eq!(
        refusal("anchor.yaml", "x: &a !class:tests.Nowhere {}\n"),
        "Cannot resolve class: tests.Nowhere at anchor.yaml:1:4"
    );
}

#[test]
fn a_marker_in_a_list_is_named_at_its_tag() {
    assert_eq!(
        refusal("seqitem.yaml", "xs:\n  - !class:tests.Nowhere {k: 1}\n"),
        "Cannot resolve class: tests.Nowhere at seqitem.yaml:2:5"
    );
}

#[test]
fn a_marker_in_a_flow_sequence_is_named_at_its_tag() {
    assert_eq!(
        refusal(
            "flowseq.yaml",
            "xs: [!class:tests.Nowhere {}, !class:tests.Other {k: 1}]\n"
        ),
        "Cannot resolve class: tests.Nowhere at flowseq.yaml:1:6"
    );
}

#[test]
fn a_selector_miss_names_the_place_then_the_resolved_selector() {
    assert_eq!(
        refusal(
            "selector.yaml",
            "x: !class:tests.Nowhere@framework=torch {}\n"
        ),
        "Cannot resolve class: tests.Nowhere@framework=torch at selector.yaml:1:4 — no class named \
         'tests.Nowhere' with framework='torch' is registered"
    );
}
