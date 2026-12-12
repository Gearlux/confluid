//! `hydraide` preprocessor: `emit` and `check` over Passes 1–7 (`load(Stage::Settled)` + `dump`).
//!
//! Guarantees:
//! - Tag and plain reserved-key inputs produce byte-identical output.
//! - Idempotence: `emit(emit(x)) == emit(x)` and `load(emit(x)) == load(x)`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use similar::TextDiff;

use crate::dumper::{dump_value_with, DumpOptions};
use crate::engine::collapse_escapes_in_value;
use crate::error::ConfluidError;
use crate::fluid::{MapKey, Value, ValueMap};
use crate::loader::{load_with, with_import_accumulator, LoadInput, LoadOptions, Stage};

fn compute_anchor_names(tree: &Value) -> HashMap<usize, String> {
    let mut paths_by_id: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    fn walk(node: &Value, path: &str, paths: &mut BTreeMap<usize, Vec<String>>) {
        match node {
            Value::Target(t) => {
                let ptr = Arc::as_ptr(t) as usize;
                let entry = paths.entry(ptr).or_default();
                entry.push(path.to_string());
                if entry.len() > 1 {
                    return;
                }
                let g = t.read().unwrap_or_else(|e| e.into_inner());
                for (k, v) in &g.kwargs {
                    let sub = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}_{k}")
                    };
                    walk(v, &sub, paths);
                }
            }
            Value::Map(m) => {
                for (k, v) in m {
                    let ks = k.to_key_string();
                    let sub = if path.is_empty() {
                        ks
                    } else {
                        format!("{path}_{ks}")
                    };
                    walk(v, &sub, paths);
                }
            }
            Value::Seq(items) => {
                for (idx, v) in items.iter().enumerate() {
                    let sub = if path.is_empty() {
                        idx.to_string()
                    } else {
                        format!("{path}_{idx}")
                    };
                    walk(v, &sub, paths);
                }
            }
            _ => {}
        }
    }

    walk(tree, "", &mut paths_by_id);

    // Order deterministically by minimum path so two identical graphs assign identical anchor names.
    let mut candidates: Vec<(usize, String, Vec<String>)> = paths_by_id
        .into_iter()
        .filter(|(_, seen)| seen.len() >= 2)
        .map(|(id, seen)| {
            let min_p = seen.iter().min().cloned().unwrap_or_default();
            (id, min_p, seen)
        })
        .collect();
    candidates.sort_by(|a, b| a.1.cmp(&b.1));

    let mut names = HashMap::new();
    let mut used: HashMap<String, usize> = HashMap::new();
    for (id, _, seen_at) in candidates {
        let best = seen_at
            .iter()
            .filter(|p| !p.is_empty())
            .min_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
            .cloned()
            .unwrap_or_default();
        let folded: String = best
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let base = if folded.is_empty() {
            "shared".to_string()
        } else {
            folded
        };
        let count = used.entry(base.clone()).or_insert(0);
        *count += 1;
        let final_name = if *count == 1 {
            base
        } else {
            format!("{base}-{count}")
        };
        names.insert(id, final_name);
    }
    names
}

/// Resolve `source` (file path or inline YAML) with `scopes` through Passes 1–7 and serialize the
/// settled plain-YAML document.
pub fn emit_with_scopes(
    source: impl Into<LoadInput>,
    scopes: &[String],
) -> Result<String, ConfluidError> {
    let opts = LoadOptions::default()
        .until(Stage::Settled)
        .scopes(scopes.iter().cloned());
    let input = source.into();
    let (res, imports) = with_import_accumulator(|| load_with(input, &opts));
    let mut tree = res?;

    if !imports.is_empty() {
        if let Value::Map(old_m) = tree {
            let mut next_m = ValueMap::with_capacity(old_m.len() + 1);
            let imp_val = if imports.len() == 1 {
                Value::Str(imports.into_iter().next().expect("len == 1"))
            } else {
                Value::Seq(imports.into_iter().map(Value::Str).collect())
            };
            next_m.insert(MapKey::Str("import".to_string()), imp_val);
            for (k, v) in old_m {
                next_m.insert(k, v);
            }
            tree = Value::Map(next_m);
        }
    }

    collapse_escapes_in_value(&mut tree);
    let anchors = compute_anchor_names(&tree);
    Ok(dump_value_with(
        &tree,
        &DumpOptions::default().anchor_names(anchors),
    ))
}

/// Resolve `source` (with no scope activations) into a settled plain-YAML string.
pub fn emit(source: impl Into<LoadInput>) -> Result<String, ConfluidError> {
    emit_with_scopes(source, &[])
}

/// Return `Ok(None)` when the file at `path` already equals its own `emit_with_scopes` output,
/// or `Ok(Some(unified_diff))` when stale.
pub fn check_with_scopes(
    path: impl AsRef<Path>,
    scopes: &[String],
) -> Result<Option<String>, ConfluidError> {
    let p = path.as_ref();
    let raw_bytes = fs::read(p)
        .map_err(|e| ConfluidError::file_not_found(format!("{}: {e}", p.display()), None))?;
    let current = String::from_utf8(raw_bytes).map_err(|e| {
        ConfluidError::config(
            format!(
                "{}: not a UTF-8 text file (invalid UTF-8 at byte {})",
                p.display(),
                e.utf8_error().valid_up_to()
            ),
            None,
        )
    })?;
    let emitted = emit_with_scopes(p, scopes)?;
    if emitted == current {
        return Ok(None);
    }
    let from_label = p.display().to_string();
    let to_label = format!("{} (resolved)", p.display());
    let diff = TextDiff::from_lines(&current, &emitted)
        .unified_diff()
        .header(&from_label, &to_label)
        .to_string();
    Ok(Some(diff))
}

/// Return `Ok(None)` when `path` is its own resolution (no scopes), else a unified diff.
pub fn check(path: impl AsRef<Path>) -> Result<Option<String>, ConfluidError> {
    check_with_scopes(path, &[])
}
