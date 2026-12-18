//! Document composition (`deep_merge`, `document_copy`) and ordered dotted-key expansion
//! (`expand_dotted_mapping`, `expand_dotted_keys`) with BC4 position stamping.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, RwLock};

use indexmap::IndexMap;

use crate::error::ConfluidError;
use crate::fluid::{MapKey, ScopeBlock, SharedTarget, TargetMarker, Value, ValueMap, ValueMapExt};

/// Check whether two target strings name the same class/callable (ignoring module prefix,
/// rejecting `@axis=...` selectors or inline `(...)` remnants).
pub fn same_marker_target(a: &str, b: &str) -> bool {
    fn short_of(s: &str) -> Option<&str> {
        let trimmed = s.strip_suffix("()").unwrap_or(s);
        if trimmed.contains('@') || trimmed.contains('(') {
            return None;
        }
        Some(trimmed.rsplit('.').next().unwrap_or(trimmed))
    }
    match (short_of(a), short_of(b)) {
        (Some(na), Some(nb)) if !na.is_empty() => na == nb,
        _ => false,
    }
}

/// Structural copy that rebuilds containers (`Map`, `Seq`, `ScopeBlock`) while preserving
/// `Target` / `Reference` / `Object` leaves by identity.
pub fn preserve_identity_copy(value: &Value) -> Value {
    match value {
        Value::Map(m) => {
            let mut out = IndexMap::with_capacity(m.len());
            for (k, v) in m {
                out.insert(k.clone(), preserve_identity_copy(v));
            }
            Value::Map(out)
        }
        Value::Seq(items) => Value::Seq(items.iter().map(preserve_identity_copy).collect()),
        Value::Scope(sb) => Value::Scope(ScopeBlock {
            dims: sb.dims.clone(),
            negate: sb.negate,
            contents: Box::new(preserve_identity_copy(&sb.contents)),
            yaml_loc: sb.yaml_loc.clone(),
        }),
        // Target, Reference, Object, and scalars keep identity.
        other => other.clone(),
    }
}

/// Load-private deep copy of a parsed document (`Value`), copying `TargetMarker`s through `memo`
/// so shared `${ref:}` markers stay shared within the copy while never mutating the caller's input.
pub fn document_copy(value: &Value, memo: &mut HashMap<usize, SharedTarget>) -> Value {
    value.deep_copy_with_memo(memo)
}

/// Convert `IndexMap<String, Value>` (`TargetMarker.kwargs`) to `ValueMap`.
pub(crate) fn string_map_to_value_map(m: &IndexMap<String, Value>) -> ValueMap {
    let mut out = IndexMap::with_capacity(m.len());
    for (k, v) in m {
        out.insert(MapKey::Str(k.clone()), v.clone());
    }
    out
}

/// Convert `ValueMap` back into `IndexMap<String, Value>` for `TargetMarker.kwargs`.
pub(crate) fn value_map_to_string_map(m: ValueMap) -> IndexMap<String, Value> {
    let mut out = IndexMap::with_capacity(m.len());
    for (k, v) in m {
        out.insert(k.to_key_string(), v);
    }
    out
}

fn clone_tuned_marker(base: &TargetMarker, new_kwargs: IndexMap<String, Value>) -> SharedTarget {
    Arc::new(RwLock::new(TargetMarker {
        target: base.target.clone(),
        partial: base.partial,
        kwargs: new_kwargs,
        yaml_loc: base.yaml_loc.clone(),
        addressed_keys: base.addressed_keys.clone(),
        order_resolved: base.order_resolved,
        late_bare_keys: base.late_bare_keys.clone(),
        dotted_out_positioned: base.dotted_out_positioned.clone(),
        live_origin: base.live_origin.clone(),
    }))
}

/// Recursively merge `overlay` onto `base`, returning a new `ValueMap`.
///
/// Rules:
/// - Re-anchors every key restated in `overlay` to the overlay's position (`shift_remove` + `insert`).
/// - An overlay `Map` over a `Target` tunes a COPY of the marker (never mutating `base`).
/// - An overlay `Target` over a `Target` of the same target & `partial` mode merges `kwargs`.
/// - Two `ScopeBlock`s with identical `(dims, negate)` merge their mapping contents.
/// - A `Reference` base is replaced.
pub fn deep_merge(base: &ValueMap, overlay: &ValueMap) -> ValueMap {
    let mut result = match preserve_identity_copy(&Value::Map(base.clone())) {
        Value::Map(m) => m,
        _ => unreachable!(),
    };

    for (key, value) in overlay {
        let existing = result.get(key).cloned();
        let merged = match (existing, value) {
            (Some(Value::Map(ex_map)), Value::Map(ov_map)) => {
                Value::Map(deep_merge(&ex_map, ov_map))
            }
            (Some(Value::Target(ex_target)), Value::Map(ov_map)) => {
                let guard = ex_target.read().unwrap_or_else(|e| e.into_inner());
                let base_vm = string_map_to_value_map(&guard.kwargs);
                let merged_vm = deep_merge(&base_vm, ov_map);
                Value::Target(clone_tuned_marker(
                    &guard,
                    value_map_to_string_map(merged_vm),
                ))
            }
            (Some(Value::Target(ex_target)), Value::Target(ov_target)) => {
                let ex_g = ex_target.read().unwrap_or_else(|e| e.into_inner());
                let ov_g = ov_target.read().unwrap_or_else(|e| e.into_inner());
                if ex_g.partial == ov_g.partial && same_marker_target(&ex_g.target, &ov_g.target) {
                    let base_vm = string_map_to_value_map(&ex_g.kwargs);
                    let ov_vm = string_map_to_value_map(&ov_g.kwargs);
                    let merged_vm = deep_merge(&base_vm, &ov_vm);
                    Value::Target(clone_tuned_marker(
                        &ex_g,
                        value_map_to_string_map(merged_vm),
                    ))
                } else {
                    preserve_identity_copy(value)
                }
            }
            (Some(Value::Scope(ex_sb)), Value::Scope(ov_sb))
                if ex_sb.dims == ov_sb.dims && ex_sb.negate == ov_sb.negate =>
            {
                let contents = match (&*ex_sb.contents, &*ov_sb.contents) {
                    (Value::Map(em), Value::Map(om)) => Value::Map(deep_merge(em, om)),
                    _ => preserve_identity_copy(&ov_sb.contents),
                };
                Value::Scope(ScopeBlock {
                    dims: ov_sb.dims.clone(),
                    negate: ov_sb.negate,
                    contents: Box::new(contents),
                    yaml_loc: ov_sb.yaml_loc.clone(),
                })
            }
            _ => preserve_identity_copy(value),
        };
        // Re-anchor at the overlay's position!
        result.shift_remove(key);
        result.insert(key.clone(), merged);
    }
    result
}

/// Merge two `IndexMap<String, Value>` maps using `deep_merge` semantics.
pub fn deep_merge_kwargs(
    base: &IndexMap<String, Value>,
    overlay: &IndexMap<String, Value>,
) -> IndexMap<String, Value> {
    let b = string_map_to_value_map(base);
    let o = string_map_to_value_map(overlay);
    value_map_to_string_map(deep_merge(&b, &o))
}

fn check_not_list_or_placeholder(
    nxt: Option<&Value>,
    full_key: &str,
    part: &str,
) -> Result<(), ConfluidError> {
    if let Some(Value::Seq(_)) = nxt {
        return Err(ConfluidError::config(
            format!(
                "the dotted key {full_key:?} steps into a LIST at {part:?} — a dotted write cannot index a list. Restate the list wholesale ({part}: [...]) at the position you want."
            ),
            None,
        ));
    }
    if let Some(Value::Str(s)) = nxt {
        if s.contains("${") {
            return Err(ConfluidError::config(
                format!(
                    "the dotted key {full_key:?} writes through {part:?}, which holds the unresolved placeholder {s:?} — a dotted write cannot land inside a substituted value. Write the keys at the placeholder's referent, or share and tune the one object with ${{ref:...}} / !ref: instead."
                ),
                None,
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_into_marker_kwargs(
    owner: &SharedTarget,
    parts: &[&str],
    full_key: &str,
    value: &Value,
    copy_value: &dyn Fn(&Value) -> Value,
    merge_leaf: &dyn Fn(&ValueMap, &ValueMap) -> ValueMap,
    stamp_positions: bool,
    top_keys: &BTreeSet<String>,
) -> Result<(), ConfluidError> {
    if parts.len() == 1 {
        let last = parts[0];
        let mut guard = owner.write().unwrap_or_else(|e| e.into_inner());
        let next_val = match (guard.kwargs.get(last), value) {
            (Some(Value::Map(prev_m)), Value::Map(val_m)) => Value::Map(merge_leaf(prev_m, val_m)),
            _ => copy_value(value),
        };
        guard.kwargs.insert(last.to_string(), next_val);
        if stamp_positions {
            guard
                .dotted_out_positioned
                .insert(last.to_string(), top_keys.clone());
        }
        return Ok(());
    }

    let part = parts[0];
    let rest = &parts[1..];
    // Inspect existing child inside `owner.kwargs`.
    let child_target = {
        let guard = owner.read().unwrap_or_else(|e| e.into_inner());
        check_not_list_or_placeholder(guard.kwargs.get(part), full_key, part)?;
        match guard.kwargs.get(part) {
            Some(Value::Target(child)) => Some(child.clone()),
            _ => None,
        }
    };
    if let Some(child) = child_target {
        return write_into_marker_kwargs(
            &child,
            rest,
            full_key,
            value,
            copy_value,
            merge_leaf,
            stamp_positions,
            top_keys,
        );
    }

    let mut guard = owner.write().unwrap_or_else(|e| e.into_inner());
    let needs_fresh = !matches!(guard.kwargs.get(part), Some(Value::Map(_)));
    if needs_fresh {
        guard
            .kwargs
            .insert(part.to_string(), Value::Map(IndexMap::new()));
    }
    let Some(Value::Map(sub_map)) = guard.kwargs.get_mut(part) else {
        unreachable!()
    };
    write_into_value_map(
        sub_map,
        rest,
        full_key,
        value,
        copy_value,
        merge_leaf,
        stamp_positions,
        top_keys,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_into_value_map(
    cur: &mut ValueMap,
    parts: &[&str],
    full_key: &str,
    value: &Value,
    copy_value: &dyn Fn(&Value) -> Value,
    merge_leaf: &dyn Fn(&ValueMap, &ValueMap) -> ValueMap,
    stamp_positions: bool,
    top_keys: &BTreeSet<String>,
) -> Result<(), ConfluidError> {
    if parts.len() == 1 {
        let last = parts[0];
        let next_val = match (cur.get_str(last), value) {
            (Some(Value::Map(prev_m)), Value::Map(val_m)) => Value::Map(merge_leaf(prev_m, val_m)),
            _ => copy_value(value),
        };
        cur.insert_str(last, next_val);
        return Ok(());
    }

    let part = parts[0];
    let rest = &parts[1..];
    check_not_list_or_placeholder(cur.get_str(part), full_key, part)?;
    if let Some(Value::Target(target_arc)) = cur.get_str(part).cloned() {
        return write_into_marker_kwargs(
            &target_arc,
            rest,
            full_key,
            value,
            copy_value,
            merge_leaf,
            stamp_positions,
            top_keys,
        );
    }

    if !matches!(cur.get_str(part), Some(Value::Map(_))) {
        cur.insert_str(part, Value::Map(IndexMap::new()));
    }
    let Some(Value::Map(sub_map)) = cur.get_str_mut(part) else {
        unreachable!()
    };
    write_into_value_map(
        sub_map,
        rest,
        full_key,
        value,
        copy_value,
        merge_leaf,
        stamp_positions,
        top_keys,
    )
}

/// Shared dotted-key expansion engine over a `ValueMap` in single-pass document order.
pub fn expand_dotted_mapping(
    mapping: &ValueMap,
    copy_value: &dyn Fn(&Value) -> Value,
    merge_leaf: &dyn Fn(&ValueMap, &ValueMap) -> ValueMap,
    stamp_positions: bool,
) -> Result<ValueMap, ConfluidError> {
    let mut result = ValueMap::with_capacity(mapping.len());
    for (key, value) in mapping {
        let Some(k_str) = key.as_str() else {
            result.insert(key.clone(), copy_value(value));
            continue;
        };
        if !k_str.contains('.') {
            let next_val = match (result.get(key), value) {
                (Some(Value::Map(prev_m)), Value::Map(val_m)) => {
                    Value::Map(merge_leaf(prev_m, val_m))
                }
                _ => copy_value(value),
            };
            result.insert(key.clone(), next_val);
            continue;
        }

        let parts: Vec<&str> = k_str.split('.').collect();
        if parts.iter().any(|p| p.is_empty()) {
            return Err(ConfluidError::config(
                format!("malformed dotted key {k_str:?}: empty path segment"),
                None,
            ));
        }

        let head = parts[0];
        let rest = &parts[1..];
        check_not_list_or_placeholder(result.get_str(head), k_str, head)?;

        if let Some(Value::Target(target_arc)) = result.get_str(head).cloned() {
            let top_keys: BTreeSet<String> = result
                .keys()
                .filter_map(|k| k.as_str().map(str::to_string))
                .collect();
            write_into_marker_kwargs(
                &target_arc,
                rest,
                k_str,
                value,
                copy_value,
                merge_leaf,
                stamp_positions,
                &top_keys,
            )?;
            continue;
        }

        if !matches!(result.get_str(head), Some(Value::Map(_))) {
            result.insert_str(head, Value::Map(IndexMap::new()));
        }
        let top_keys: BTreeSet<String> = result
            .keys()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect();
        let Some(Value::Map(sub_map)) = result.get_str_mut(head) else {
            unreachable!()
        };
        write_into_value_map(
            sub_map,
            rest,
            k_str,
            value,
            copy_value,
            merge_leaf,
            stamp_positions,
            &top_keys,
        )?;
    }
    Ok(result)
}

/// Top-level Pass-5 dotted-key expansion (`stamp_positions = true` for BC4).
pub fn expand_dotted_keys(data: &ValueMap) -> Result<ValueMap, ConfluidError> {
    expand_dotted_mapping(data, &preserve_identity_copy, &deep_merge, true)
}

/// Shallow last-write union used when expanding dotted keys inside broadcast blocks.
pub fn shallow_merge_maps(a: &ValueMap, b: &ValueMap) -> ValueMap {
    let mut out = a.clone();
    for (k, v) in b {
        out.shift_remove(k);
        out.insert(k.clone(), v.clone());
    }
    out
}
