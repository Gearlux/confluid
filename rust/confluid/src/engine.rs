//! Passes 7–9 materialization engine: `settle` (Pass 7), `instantiate` (Pass 8), post-order
//! `solidify` (Pass 9), `flow`, `cast`, `collapse_escapes`, and the §24 `Partial` build cache.
//!
//! Imports nothing from `loader`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use indexmap::IndexMap;
use loggair::get_logger;

use crate::broadcast::{
    broadcast_pool, cascade_scalar_positions, clear_pass_caches, holds_marker, is_glob_key,
    late_bare_keys_per_slot, merge_bare_pool_into_kwargs, pop_glob_routing, prepare_kwargs,
    refuse_if_undeclared, splice_kwargs_at_slot, tune_marker, KeyScope, View,
};
use crate::error::ConfluidError;
use crate::fluid::{
    addressed_keys_of, is_order_resolved, late_bare_keys_of, MapKey, ReferenceMarker, SharedObject,
    SharedTarget, TargetMarker, Value, ValueMap, ValueMapExt,
};
use crate::merger::string_map_to_value_map;
use crate::registry::{global_registry, parse_target_spec, resolve_selector_values, RegistryEntry};
use crate::report::ConfigurationReport;
use crate::resolver::{first_segment, lookup_path_found, refuse_attribute_reference};
use crate::state::{current_context, current_report, with_pass_state};
use crate::traits::{sync_pinned_extra, ConfluidValue};
use crate::validation::{get_policy, with_init_mode, FieldConstraints};

thread_local! {
    static SUPPRESS_SOLIDIFY: Cell<bool> = const { Cell::new(false) };
    static INSTANCE_MEMO: RefCell<Option<HashMap<usize, Value>>> = const { RefCell::new(None) };
    static MEMO_KEEPALIVE: RefCell<Vec<SharedTarget>> = const { RefCell::new(Vec::new()) };
}

fn with_suppress_solidify<R>(suppress: bool, f: impl FnOnce() -> R) -> R {
    let prev = SUPPRESS_SOLIDIFY.with(|c| {
        let old = c.get();
        if suppress {
            c.set(true);
        }
        old
    });
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            SUPPRESS_SOLIDIFY.with(|c| c.set(self.0));
        }
    }
    let _g = Guard(prev);
    f()
}

fn is_definition_shaped(v: &Value) -> bool {
    match v {
        Value::Target(_) | Value::Reference(_) | Value::Seq(_) => true,
        Value::Map(m) => m.values().any(is_definition_shaped),
        _ => false,
    }
}

/// Register a document's top-level keys as unused-tracking candidates on `report`.
pub fn register_document_keys(report: &mut ConfigurationReport, config: &ValueMap) {
    for (raw_k, v) in config {
        let k = raw_k.to_key_string();
        if k == "*" || k == "**" {
            if let Value::Map(sub) = v {
                for (leaf_k, lv) in sub {
                    if !matches!(lv, Value::Map(_)) {
                        report.add_config_keys([format!("{k}.{leaf_k}")]);
                    }
                }
                continue;
            }
        }
        if !is_definition_shaped(v) {
            report.add_config_keys([k]);
        }
    }
}

/// Pass 7 alone: broadcast-resolve and reference-settle a prepared document without constructing
/// any live objects.
pub fn settle(data: &Value, context: Option<&Value>) -> Result<Value, ConfluidError> {
    clear_pass_caches();
    let effective_ctx = context
        .cloned()
        .or_else(|| matches!(data, Value::Map(_)).then(|| data.clone()));
    let rep = current_report();
    with_pass_state(effective_ctx.clone().map(Arc::new), rep, |flow_memo| {
        let parent_view = effective_ctx
            .as_ref()
            .and_then(Value::as_map)
            .map(View::from_value_map);
        flow_recursive(data, parent_view.as_ref(), None, None, flow_memo)
    })
}

/// Passes 7–9 on prepared data: `settle` -> `instantiate` -> post-order `solidify`.
pub fn materialize(
    data: &Value,
    context: Option<&Value>,
    solidify: bool,
) -> Result<Value, ConfluidError> {
    clear_pass_caches();
    let effective_ctx = context
        .cloned()
        .or_else(|| matches!(data, Value::Map(_)).then(|| data.clone()));
    let rep = current_report();
    if let (Some(ref rep_arc), Some(Value::Map(ref ctx_m))) = (&rep, &effective_ctx) {
        let mut g = rep_arc.lock().unwrap_or_else(|e| e.into_inner());
        register_document_keys(&mut g, ctx_m);
    }

    with_suppress_solidify(!solidify, || {
        with_pass_state(effective_ctx.clone().map(Arc::new), rep, |flow_memo| {
            let prev_inst = INSTANCE_MEMO.with(|c| c.replace(Some(HashMap::new())));
            struct InstGuard(Option<HashMap<usize, Value>>);
            impl Drop for InstGuard {
                fn drop(&mut self) {
                    INSTANCE_MEMO.with(|c| {
                        *c.borrow_mut() = self.0.take();
                    });
                    MEMO_KEEPALIVE.with(|k| k.borrow_mut().clear());
                }
            }
            let _ig = InstGuard(prev_inst);

            let parent_view = effective_ctx
                .as_ref()
                .and_then(Value::as_map)
                .map(View::from_value_map);
            let settled = flow_recursive(data, parent_view.as_ref(), None, None, flow_memo)?;
            instantiate(&settled)
        })
    })
}

fn selector_detail(spec: &str, ctx: Option<&Value>) -> String {
    let Ok((name, raw_sel)) = parse_target_spec(spec, None) else {
        return String::new();
    };
    if raw_sel.is_empty() {
        return String::new();
    }
    let Ok(resolved) = resolve_selector_values(&raw_sel, ctx, None) else {
        return String::new();
    };
    let shown: Vec<String> = resolved
        .iter()
        .map(|(axis, val)| format!("{axis}={}", py_repr(val)))
        .collect();
    format!(
        " — no class named {} with {} is registered",
        py_repr(&name),
        shown.join(", ")
    )
}

/// `text` as Python's `repr()` writes a string: single quotes, double ones when it holds a `'`.
fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn verify_target_resolvable(marker: &SharedTarget) -> Result<RegistryEntry, ConfluidError> {
    let (target_str, loc) = {
        let g = marker.read().unwrap_or_else(|e| e.into_inner());
        (g.target.clone(), g.yaml_loc.clone())
    };
    let ctx = current_context();
    match global_registry().resolve_class(&target_str, false, ctx.as_deref(), loc.as_ref())? {
        Some(entry) => Ok(entry),
        None => {
            let detail = selector_detail(&target_str, ctx.as_deref());
            // Python's order: the name, its place, then why a selector found nothing.
            let named =
                crate::error::with_loc(format!("Cannot resolve class: {target_str}"), loc.as_ref());
            Err(ConfluidError::UnknownClass {
                message: format!("{named}{detail}"),
                loc,
            })
        }
    }
}

fn flow_recursive(
    data: &Value,
    parent_context: Option<&View>,
    slot_key: Option<&str>,
    descend_context: Option<&View>,
    flow_memo: &Arc<Mutex<HashMap<usize, Value>>>,
) -> Result<Value, ConfluidError> {
    match data {
        Value::Map(map) => {
            let local_ctx = if let Some(pctx) = parent_context {
                let mut v = View::new();
                v.scopes = pctx.scopes.clone();
                let mut spliced = false;
                for (k, pv) in &pctx.entries {
                    if !spliced && Some(k.as_str()) == slot_key && pv == data {
                        for (gk, gv) in map {
                            let gs = gk.to_key_string();
                            v.pop(&gs);
                            v.set(gs, gv.clone(), KeyScope::Bare);
                        }
                        spliced = true;
                        continue;
                    }
                    let sc = pctx.scope_of(k);
                    v.pop(k);
                    v.set(k.clone(), pv.clone(), sc);
                }
                if !spliced {
                    for (gk, gv) in map {
                        let gs = gk.to_key_string();
                        v.pop(&gs);
                        v.set(gs, gv.clone(), KeyScope::Bare);
                    }
                }
                v
            } else {
                View::from_value_map(map)
            };

            let mut out = ValueMap::with_capacity(map.len());
            for (k, v) in map {
                let ks = k.to_key_string();
                let settled_v = flow_recursive(v, Some(&local_ctx), Some(&ks), None, flow_memo)?;
                out.insert(k.clone(), settled_v);
            }
            Ok(Value::Map(out))
        }

        Value::Target(marker) => {
            let raw_ptr = Arc::as_ptr(marker) as usize;
            if let Some(hit) = flow_memo
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&raw_ptr)
                .cloned()
            {
                return Ok(hit);
            }
            // Pin input marker so its heap address cannot be recycled during this pass (§16).
            MEMO_KEEPALIVE.with(|ka| ka.borrow_mut().push(marker.clone()));

            // Pass 7 verifies target resolvability (strict) so `hydraide` catches typos & ambiguity!
            let _entry = verify_target_resolvable(marker)?;

            let (target_name, own_kwargs, partial, loc, dotted_pos, live_orig) = {
                let g = marker.read().unwrap_or_else(|e| e.into_inner());
                (
                    g.target.clone(),
                    g.kwargs.clone(),
                    g.partial,
                    g.yaml_loc.clone(),
                    g.dotted_out_positioned.clone(),
                    g.live_origin.clone(),
                )
            };

            let empty_view = View::new();
            let pview = parent_context.unwrap_or(&empty_view);

            let self_key_owned: Option<String> = if parent_context.is_some() {
                if let Some(sk) = slot_key.filter(|k| pview.entries.contains_key(*k)) {
                    Some(sk.to_string())
                } else {
                    pview.entries.iter().find_map(|(k, v)| {
                        let is_me = matches!(v, Value::Target(t) if Arc::ptr_eq(t, marker));
                        if is_me || holds_marker(v, marker) {
                            Some(k.clone())
                        } else {
                            None
                        }
                    })
                }
            } else {
                None
            };

            let merged_kwargs = prepare_kwargs(
                &target_name,
                &own_kwargs,
                pview,
                Some(marker),
                self_key_owned.as_deref(),
            )?;

            let base_for_splice = descend_context.or(parent_context).unwrap_or(&empty_view);
            let child_ctx = splice_kwargs_at_slot(
                base_for_splice,
                self_key_owned.as_deref(),
                &merged_kwargs,
                Some(&target_name),
            );

            let beaten = merged_kwargs.beaten_per_slot.clone();
            let mut resolved_kwargs = IndexMap::new();
            for (k, v) in &merged_kwargs.entries {
                if is_glob_key(k) || merged_kwargs.scope_of(k) == KeyScope::Strict {
                    continue;
                }
                let narrowed_opt = beaten.get(k).filter(|s| !s.is_empty()).map(|lost| {
                    let mut nar = child_ctx.copy_view();
                    for bk in lost {
                        nar.pop(bk);
                    }
                    if let Some(Value::Map(rider)) = nar.entries.get("**").cloned() {
                        if lost.iter().any(|bk| rider.contains_str(bk)) {
                            let mut next_r = ValueMap::new();
                            for (rk, rv) in rider {
                                if !lost.contains(&rk.to_key_string()) {
                                    next_r.insert(rk, rv);
                                }
                            }
                            let sc = nar.scope_of("**");
                            nar.set("**", Value::Map(next_r), sc);
                        }
                    }
                    nar
                });

                let sub_pctx = narrowed_opt.as_ref().unwrap_or(&child_ctx);
                let sub_descend = if narrowed_opt.is_some() {
                    Some(&child_ctx)
                } else {
                    None
                };
                let settled_child =
                    flow_recursive(v, Some(sub_pctx), Some(k), sub_descend, flow_memo)?;
                resolved_kwargs.insert(k.clone(), settled_child);
            }

            let addressed: BTreeSet<String> = resolved_kwargs
                .keys()
                .filter(|k| merged_kwargs.scope_of(k) != KeyScope::Bare)
                .cloned()
                .collect();

            let mut late = late_bare_keys_per_slot(&child_ctx, &resolved_kwargs);
            if !beaten.is_empty() {
                let pool = cascade_scalar_positions(&child_ctx);
                for (slot, out_pos) in &beaten {
                    if resolved_kwargs.contains_key(slot) {
                        let winners: BTreeSet<String> = pool
                            .keys()
                            .filter(|k| !out_pos.contains(*k))
                            .cloned()
                            .collect();
                        late.insert(slot.clone(), winners);
                    }
                }
            }

            let settled_marker = Arc::new(RwLock::new(TargetMarker {
                target: target_name,
                partial,
                kwargs: resolved_kwargs,
                yaml_loc: loc,
                addressed_keys: Some(addressed),
                order_resolved: true,
                late_bare_keys: late,
                dotted_out_positioned: dotted_pos,
                live_origin: live_orig,
            }));
            let res_val = Value::Target(settled_marker.clone());
            MEMO_KEEPALIVE.with(|ka| ka.borrow_mut().push(settled_marker));
            flow_memo
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(raw_ptr, res_val.clone());
            Ok(res_val)
        }

        Value::Reference(ref_m) => settle_reference(ref_m, parent_context, flow_memo),

        Value::Seq(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(flow_recursive(
                    item,
                    parent_context,
                    slot_key,
                    None,
                    flow_memo,
                )?);
            }
            Ok(Value::Seq(out))
        }

        other => Ok(other.clone()),
    }
}

fn settle_reference(
    ref_m: &ReferenceMarker,
    parent_context: Option<&View>,
    flow_memo: &Arc<Mutex<HashMap<usize, Value>>>,
) -> Result<Value, ConfluidError> {
    let root_val = current_context()
        .map(|a| (*a).clone())
        .unwrap_or_else(Value::empty_map);
    let scope_val = parent_context
        .map(View::to_value)
        .unwrap_or_else(|| root_val.clone());
    let target = &ref_m.path;
    let is_self = |v: &Value| -> bool {
        matches!(v, Value::Reference(r) if r.path == ref_m.path && r.yaml_loc == ref_m.yaml_loc)
    };

    for ctx in [&scope_val, &root_val] {
        if let Some(m) = ctx.as_map() {
            if let Some(hit) = m.get_str(target) {
                if !is_self(hit) {
                    report_top_level_read(target, ctx, &root_val);
                    return flow_recursive(hit, parent_context, None, None, flow_memo);
                }
            }
        }
    }

    let in_scope = scope_val.as_map().is_some_and(|m| m.contains_str(target));
    let in_root = root_val.as_map().is_some_and(|m| m.contains_str(target));
    if in_scope || in_root {
        return Err(ConfluidError::reference(
            format!(
                "Self-referential !ref:{target}: the only {target:?} in scope is this reference itself. Define a top-level {target:?} key, or remove the reference."
            ),
            ref_m.yaml_loc.as_ref(),
        ));
    }

    let first = first_segment(target);
    let check_ctx = if root_val.as_map().is_some_and(|m| m.contains_str(&first)) {
        &root_val
    } else {
        &scope_val
    };
    refuse_attribute_reference(target, Some(check_ctx), ref_m.yaml_loc.as_ref())?;

    for ctx in [&scope_val, &root_val] {
        if let Some(found) = lookup_path_found(target, ctx)? {
            if !is_self(&found) {
                report_top_level_read(&first, ctx, &root_val);
                return if matches!(
                    found,
                    Value::Target(_) | Value::Reference(_) | Value::Map(_) | Value::Seq(_)
                ) {
                    flow_recursive(&found, parent_context, None, None, flow_memo)
                } else {
                    Ok(found)
                };
            }
        }
    }

    Err(ConfluidError::reference(
        format!(
            "Cannot resolve !ref:{target}: no key in scope, no structural path and no registered name matches it."
        ),
        ref_m.yaml_loc.as_ref(),
    ))
}

/// A reference read the document's top-level `head`: the active report counts that key as used.
///
/// Only when the value read is the top-level entry: a nearer key of the same name that answered the reference
/// leaves the top-level key as unused as it was.
fn report_top_level_read(head: &str, ctx: &Value, root: &Value) {
    let Some(report) = current_report() else {
        return;
    };
    let (Some(ctx_map), Some(root_map)) = (ctx.as_map(), root.as_map()) else {
        return;
    };
    if let Some(top) = root_map.get_str(head) {
        if ctx_map.get_str(head) == Some(top) {
            report
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_used(head);
        }
    }
}

fn unescape_str(s: &str) -> String {
    if s.contains("$$") {
        s.replace("$$", "$")
    } else {
        s.to_string()
    }
}

/// Collapse `$$` -> `$` in place across a `Value` / `TargetMarker` at the document->objects boundary.
pub fn collapse_escapes_in_value(val: &mut Value) {
    match val {
        Value::Str(s) => {
            if s.contains("$$") {
                *s = s.replace("$$", "$");
            }
        }
        Value::Seq(items) => {
            for item in items.iter_mut() {
                collapse_escapes_in_value(item);
            }
        }
        Value::Map(m) => {
            let old = std::mem::take(m);
            for (k, mut v) in old {
                collapse_escapes_in_value(&mut v);
                let new_k = match k {
                    MapKey::Str(s) => MapKey::Str(unescape_str(&s)),
                    MapKey::Int(i) => MapKey::Int(i),
                };
                m.insert(new_k, v);
            }
        }
        Value::Target(t) => {
            let mut g = t.write().unwrap_or_else(|e| e.into_inner());
            let old_kw = std::mem::take(&mut g.kwargs);
            for (k, mut v) in old_kw {
                collapse_escapes_in_value(&mut v);
                g.kwargs.insert(unescape_str(&k), v);
            }
        }
        _ => {}
    }
}

/// Pass 8: build every non-partial `TargetMarker` in a settled `Value` tree at any depth.
pub fn instantiate(data: &Value) -> Result<Value, ConfluidError> {
    match data {
        Value::Target(marker) => {
            let mut wrapped = Value::Target(marker.clone());
            collapse_escapes_in_value(&mut wrapped);
            let is_partial = marker.read().unwrap_or_else(|e| e.into_inner()).partial;
            if is_partial {
                Ok(Value::Target(marker.clone()))
            } else {
                instantiate_target_marker(marker)
            }
        }
        Value::Reference(ref_m) => flow_reference_marker(ref_m),
        Value::Map(m) => {
            let mut out = ValueMap::with_capacity(m.len());
            for (k, v) in m {
                let new_k = match k {
                    MapKey::Str(s) => MapKey::Str(unescape_str(s)),
                    MapKey::Int(i) => MapKey::Int(*i),
                };
                out.insert(new_k, instantiate(v)?);
            }
            Ok(Value::Map(out))
        }
        Value::Seq(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(instantiate(item)?);
            }
            Ok(Value::Seq(out))
        }
        Value::Str(s) => Ok(Value::Str(unescape_str(s))),
        other => Ok(other.clone()),
    }
}

// ---- §24 Deferred `Partial` build cache ------------------------------------

#[derive(Clone, PartialEq)]
enum CacheAtom {
    Null,
    Bool(bool),
    Int(i64),
    Float(u64),
    Str(String),
    Seq(Vec<CacheAtom>),
    Map(Vec<(String, CacheAtom)>),
    Marker(usize, Vec<(String, CacheAtom)>),
    Object(usize),
}

fn snapshot_atom(v: &Value) -> CacheAtom {
    match v {
        Value::Null => CacheAtom::Null,
        Value::Bool(b) => CacheAtom::Bool(*b),
        Value::Int(i) => CacheAtom::Int(*i),
        Value::Float(f) => CacheAtom::Float(f.to_bits()),
        Value::Str(s) => CacheAtom::Str(s.clone()),
        Value::Seq(items) => CacheAtom::Seq(items.iter().map(snapshot_atom).collect()),
        Value::Map(m) => CacheAtom::Map(
            m.iter()
                .map(|(k, val)| (k.to_key_string(), snapshot_atom(val)))
                .collect(),
        ),
        Value::Target(t) => {
            let ptr = Arc::as_ptr(t) as usize;
            let g = t.read().unwrap_or_else(|e| e.into_inner());
            let kw = g
                .kwargs
                .iter()
                .map(|(k, val)| (k.clone(), snapshot_atom(val)))
                .collect();
            CacheAtom::Marker(ptr, kw)
        }
        Value::Reference(r) => CacheAtom::Str(format!("@ref:{}", r.path)),
        Value::Scope(_) => CacheAtom::Null,
        Value::Object(o) => CacheAtom::Object(o.raw_ptr),
    }
}

#[derive(Clone, PartialEq)]
struct PartialFingerprint {
    marker_kwargs: Vec<(String, CacheAtom)>,
    runtime_kwargs: Vec<(String, CacheAtom)>,
    suppress_solidify: bool,
}

struct CachedPartialBuild {
    weak_marker: Weak<RwLock<TargetMarker>>,
    fingerprint: PartialFingerprint,
    built: Value,
}

fn partial_build_cache() -> &'static Mutex<HashMap<usize, CachedPartialBuild>> {
    static CACHE: OnceLock<Mutex<HashMap<usize, CachedPartialBuild>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn build_fingerprint(
    marker: &SharedTarget,
    runtime_kwargs: &IndexMap<String, Value>,
) -> PartialFingerprint {
    let g = marker.read().unwrap_or_else(|e| e.into_inner());
    PartialFingerprint {
        marker_kwargs: g
            .kwargs
            .iter()
            .map(|(k, v)| (k.clone(), snapshot_atom(v)))
            .collect(),
        runtime_kwargs: runtime_kwargs
            .iter()
            .map(|(k, v)| (k.clone(), snapshot_atom(v)))
            .collect(),
        suppress_solidify: SUPPRESS_SOLIDIFY.with(Cell::get),
    }
}

/// Flow a deferred `Partial` marker with optional `runtime_kwargs`, consulting §24's per-marker cache.
pub fn flow_partial_marker(
    marker: &SharedTarget,
    runtime_kwargs: &IndexMap<String, Value>,
) -> Result<Value, ConfluidError> {
    let entry = verify_target_resolvable(marker)?;
    let fp = build_fingerprint(marker, runtime_kwargs);
    let ptr = Arc::as_ptr(marker) as usize;

    if !entry.marks.random {
        let mut cache = partial_build_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, v| v.weak_marker.strong_count() > 0);
        if let Some(hit) = cache.get(&ptr) {
            if hit.fingerprint == fp {
                let out = hit.built.clone();
                maybe_solidify_value(&out)?;
                return Ok(out);
            }
        }
    }

    let built = flow_target_internal(marker, &entry, runtime_kwargs)?;
    if !entry.marks.random {
        let mut cache = partial_build_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.insert(
            ptr,
            CachedPartialBuild {
                weak_marker: Arc::downgrade(marker),
                fingerprint: fp,
                built: built.clone(),
            },
        );
    }
    Ok(built)
}

/// Instantiate a `TargetMarker` (consulting per-pass `INSTANCE_MEMO` when `partial == false`).
pub fn instantiate_target_marker(marker: &SharedTarget) -> Result<Value, ConfluidError> {
    let ptr = Arc::as_ptr(marker) as usize;
    let is_partial = marker.read().unwrap_or_else(|e| e.into_inner()).partial;
    if !is_partial {
        if let Some(cached) =
            INSTANCE_MEMO.with(|c| c.borrow().as_ref().and_then(|m| m.get(&ptr).cloned()))
        {
            return Ok(cached);
        }
    }
    let entry = verify_target_resolvable(marker)?;
    let built = flow_target_internal(marker, &entry, &IndexMap::new())?;
    if !is_partial {
        INSTANCE_MEMO.with(|c| {
            if let Some(ref mut m) = *c.borrow_mut() {
                m.insert(ptr, built.clone());
            }
        });
        MEMO_KEEPALIVE.with(|ka| ka.borrow_mut().push(marker.clone()));
    }
    Ok(built)
}

fn resolve_kwarg_value(
    v: &Value,
    broadcast_ctx: &View,
    slot_is_partial: bool,
    owner_name: &str,
    slot_name: &str,
) -> Result<Value, ConfluidError> {
    match v {
        Value::Target(child_m) => {
            let ptr = Arc::as_ptr(child_m) as usize;
            let child_partial = child_m.read().unwrap_or_else(|e| e.into_inner()).partial;
            if !child_partial && !slot_is_partial {
                if let Some(hit) =
                    INSTANCE_MEMO.with(|c| c.borrow().as_ref().and_then(|m| m.get(&ptr).cloned()))
                {
                    return Ok(hit);
                }
            }

            let (mut broadcasted, already_ordered, tgt_str, loc, addr, late, dotted, live_orig) = {
                let g = child_m.read().unwrap_or_else(|e| e.into_inner());
                (
                    g.kwargs.clone(),
                    is_order_resolved(&g),
                    g.target.clone(),
                    g.yaml_loc.clone(),
                    g.addressed_keys.clone(),
                    g.late_bare_keys.clone(),
                    g.dotted_out_positioned.clone(),
                    g.live_origin.clone(),
                )
            };
            let protected: BTreeSet<String> = if already_ordered {
                broadcasted.keys().cloned().collect()
            } else {
                BTreeSet::new()
            };
            let rep_arc = current_report();
            let mut cb = |bk: &str, bv: &Value| {
                if let Some(ref rep) = rep_arc {
                    let mut rg = rep.lock().unwrap_or_else(|e| e.into_inner());
                    rg.record_applied(bk, &tgt_str, "nested-class", &bv.short_display(), None, &[]);
                    rg.mark_used(bk);
                }
            };
            merge_bare_pool_into_kwargs(
                &mut broadcasted,
                broadcast_ctx,
                &tgt_str,
                &protected,
                "nested-class",
                if rep_arc.is_some() {
                    Some(&mut cb)
                } else {
                    None
                },
            );

            let effective_partial = child_partial || slot_is_partial;
            if !child_partial && slot_is_partial {
                let logger = get_logger("confluid.engine");
                loggair::debug!(
                    logger,
                    "Config slot {:?} on {} is declared deferred; its '_target_:' value is kept as a marker for the owning class to build.",
                    slot_name,
                    owner_name
                );
            }
            let copy_m = Arc::new(RwLock::new(TargetMarker {
                target: tgt_str,
                partial: effective_partial,
                kwargs: broadcasted,
                yaml_loc: loc,
                addressed_keys: addr,
                order_resolved: already_ordered,
                late_bare_keys: late,
                dotted_out_positioned: dotted,
                live_origin: live_orig,
            }));
            MEMO_KEEPALIVE.with(|ka| ka.borrow_mut().push(copy_m.clone()));

            if effective_partial {
                return Ok(Value::Target(copy_m));
            }
            let built = instantiate_target_marker(&copy_m)?;
            INSTANCE_MEMO.with(|c| {
                if let Some(ref mut m) = *c.borrow_mut() {
                    m.insert(ptr, built.clone());
                }
            });
            MEMO_KEEPALIVE.with(|ka| ka.borrow_mut().push(child_m.clone()));
            Ok(built)
        }
        Value::Reference(r) => {
            if current_context().is_some() {
                match flow_reference_marker(r) {
                    Ok(val) => Ok(val),
                    Err(ConfluidError::ReferenceResolution { .. }) => {
                        Ok(Value::Reference(r.clone()))
                    }
                    Err(other) => Err(other),
                }
            } else {
                Ok(Value::Reference(r.clone()))
            }
        }
        Value::Seq(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_kwarg_value(
                    item,
                    broadcast_ctx,
                    slot_is_partial,
                    owner_name,
                    slot_name,
                )?);
            }
            Ok(Value::Seq(out))
        }
        Value::Map(m) => {
            let mut out = ValueMap::with_capacity(m.len());
            for (k, dv) in m {
                out.insert(
                    k.clone(),
                    resolve_kwarg_value(dv, broadcast_ctx, slot_is_partial, owner_name, slot_name)?,
                );
            }
            Ok(Value::Map(out))
        }
        other => Ok(other.clone()),
    }
}

fn flow_target_internal(
    marker: &SharedTarget,
    entry: &RegistryEntry,
    runtime_kwargs: &IndexMap<String, Value>,
) -> Result<Value, ConfluidError> {
    let (mut merged, loc, addr_opt, late_map) = {
        let g = marker.read().unwrap_or_else(|e| e.into_inner());
        (
            g.kwargs.clone(),
            g.yaml_loc.clone(),
            addressed_keys_of(&g).cloned(),
            late_bare_keys_of(&g).clone(),
        )
    };
    for (rk, rv) in runtime_kwargs {
        merged.insert(rk.clone(), rv.clone());
    }

    let glob_pool = pop_glob_routing(&mut merged, &entry.key);
    let root_pool = current_context()
        .and_then(|c| c.as_map().map(View::from_value_map))
        .map(|v| broadcast_pool(&v))
        .unwrap_or_else(|| glob_pool.clone());

    let partial_slots: BTreeSet<&str> = entry
        .slots
        .iter()
        .filter(|s| s.partial)
        .map(|s| s.name)
        .collect();
    let declared_slots: BTreeSet<&str> = entry.slots.iter().map(|s| s.name).collect();

    // ENG-1: tune constructor-default markers when the config supplies a mapping at that slot!
    for slot in &entry.slots {
        if let Some(dfn) = slot.default_value {
            if let Value::Target(def_marker) = dfn() {
                if !runtime_kwargs.contains_key(slot.name) {
                    if let Some(Value::Map(ov_map)) = merged.get(slot.name).cloned() {
                        let tuned = tune_marker(&def_marker, &ov_map);
                        let late = late_map.get(slot.name).cloned().unwrap_or_default();
                        let mut late_view = View::new();
                        for (bk, bv) in &root_pool.entries {
                            if late.contains(bk) {
                                late_view.set(bk.clone(), bv.clone(), root_pool.scope_of(bk));
                            }
                        }
                        let mut tuned_val = Value::Target(tuned);
                        if !late_view.entries.is_empty() {
                            tuned_val = resolve_kwarg_value(
                                &tuned_val,
                                &late_view,
                                partial_slots.contains(slot.name),
                                &entry.name,
                                slot.name,
                            )?;
                        }
                        if let Value::Target(ref tm) = tuned_val {
                            tm.write().unwrap_or_else(|e| e.into_inner()).order_resolved = true;
                        }
                        merged.insert(slot.name.to_string(), tuned_val);
                    }
                }
            }
        }
    }

    // Resolve nested markers inside `merged`.
    let mut resolved_merged = IndexMap::with_capacity(merged.len());
    for (k, v) in &merged {
        let is_part = partial_slots.contains(k.as_str());
        let rv = resolve_kwarg_value(v, &glob_pool, is_part, &entry.name, k)?;
        resolved_merged.insert(k.clone(), rv);
    }

    // Split constructor kwargs vs post-init extras (BC14 for `#[confluid(extra_kwargs)]`!).
    let mut ctor_kwargs = IndexMap::new();
    let mut post_init_extras = IndexMap::new();

    for (k, v) in &resolved_merged {
        if is_glob_key(k) {
            continue;
        }
        if declared_slots.contains(k.as_str()) {
            ctor_kwargs.insert(k.clone(), v.clone());
        } else if entry.marks.accepts_var_kwargs {
            // BC14: addressed or runtime kwargs go to constructor `extra_kwargs`;
            // bare broadcast keys go to `post_init_extras` (`ObjectCell.extra_attrs`)!
            let is_addressed = runtime_kwargs.contains_key(k)
                || addr_opt.as_ref().map_or(true, |set| set.contains(k));
            if is_addressed {
                ctor_kwargs.insert(k.clone(), v.clone());
            } else {
                post_init_extras.insert(k.clone(), v.clone());
            }
        } else {
            // Undeclared addressed key on a struct without `extra_kwargs`: check `strict_attrs`, warn + record.
            let is_addressed = runtime_kwargs.contains_key(k)
                || addr_opt.as_ref().map_or(true, |set| set.contains(k));
            if is_addressed {
                refuse_if_undeclared(Some(entry), k, loc.as_ref())?;
                if !entry.marks.broadcast_attrs.contains(k) {
                    let logger = get_logger("confluid.engine");
                    let loc_s = loc
                        .as_ref()
                        .map(crate::error::YamlLoc::at_suffix)
                        .unwrap_or_default();
                    loggair::warning!(
                        logger,
                        "{} has no attribute {:?}{} — set as a post-init attribute anyway.",
                        entry.name,
                        k,
                        loc_s
                    );
                    if let Some(rep) = current_report() {
                        rep.lock().unwrap_or_else(|e| e.into_inner()).record_failed(
                            k,
                            &entry.name,
                            "unknown-attribute",
                            None,
                        );
                    }
                }
            }
            post_init_extras.insert(k.clone(), v.clone());
        }
    }

    let captured_snapshot = ctor_kwargs.clone();
    let yaml_mode = get_policy()?.yaml;
    let built = with_init_mode(yaml_mode, || {
        (entry.builder)(
            &mut ctor_kwargs,
            &captured_snapshot,
            &post_init_extras,
            yaml_mode,
            loc.as_ref(),
        )
    })?;

    // Broadcast onto any default `Partial<T>` / `TargetMarker` slots that were not supplied in `ctor_kwargs`!
    if let Value::Object(ref obj) = built {
        broadcast_onto_default_marker_slots(
            obj,
            entry,
            &captured_snapshot,
            &root_pool,
            yaml_mode,
            loc.as_ref(),
        )?;
        sync_pinned_extra(obj);
    }

    maybe_solidify_value(&built)?;
    Ok(built)
}

fn broadcast_onto_default_marker_slots(
    obj: &SharedObject,
    entry: &RegistryEntry,
    ctor_supplied: &IndexMap<String, Value>,
    root_pool: &View,
    mode: crate::validation::ValidationMode,
    loc: Option<&crate::error::YamlLoc>,
) -> Result<(), ConfluidError> {
    if root_pool.entries.is_empty() {
        return Ok(());
    }
    let partial_slots: BTreeSet<&str> = entry
        .slots
        .iter()
        .filter(|s| s.partial)
        .map(|s| s.name)
        .collect();
    for slot in &entry.slots {
        if ctor_supplied.contains_key(slot.name) {
            continue;
        }
        let cur_val = {
            let inst = obj.instance.read().unwrap_or_else(|e| e.into_inner());
            inst.get_slot_value(slot.name)
        };
        if let Some(Value::Target(ref def_m)) = cur_val {
            // Copy default marker per host so two hosts never share one default instance (ENG-16).
            let mut memo = HashMap::new();
            let copied_val = Value::Target(
                def_m
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .deep_copy(&mut memo),
            );
            let resolved = resolve_kwarg_value(
                &copied_val,
                root_pool,
                partial_slots.contains(slot.name),
                &entry.name,
                slot.name,
            )?;
            let mut inst = obj.instance.write().unwrap_or_else(|e| e.into_inner());
            inst.set_slot_value(slot.name, resolved, mode, loc)?;
        }
    }
    Ok(())
}

fn flow_reference_marker(ref_m: &ReferenceMarker) -> Result<Value, ConfluidError> {
    let ctx_opt = current_context();
    if let Some(ref ctx) = ctx_opt {
        if let Some(m) = ctx.as_map() {
            if let Some(exact) = m.get_str(&ref_m.path) {
                return flow_value(exact, true);
            }
        }
        refuse_attribute_reference(&ref_m.path, Some(ctx), ref_m.yaml_loc.as_ref())?;
        if let Some(found) = lookup_path_found(&ref_m.path, ctx)? {
            return flow_value(&found, true);
        }
    }
    Err(ConfluidError::reference(
        format!("Cannot resolve Reference: {}", ref_m.path),
        ref_m.yaml_loc.as_ref(),
    ))
}

fn maybe_solidify_value(val: &Value) -> Result<(), ConfluidError> {
    if SUPPRESS_SOLIDIFY.with(Cell::get) {
        return Ok(());
    }
    if let Value::Object(obj) = val {
        let mut inst = obj.instance.write().unwrap_or_else(|e| e.into_inner());
        inst.run_solidify()?;
    }
    Ok(())
}

/// Public `flow()` dispatcher: materializes a `Target` / `PartialClass` / `Reference` `Value`
/// (even when `partial == true`), or passes an already-live `Value::Object` through while running
/// `solidify()` unless `solidify == false`.
pub fn flow_value(val: &Value, solidify: bool) -> Result<Value, ConfluidError> {
    with_suppress_solidify(!solidify, || match val {
        Value::Target(marker) => {
            let is_partial = marker.read().unwrap_or_else(|e| e.into_inner()).partial;
            if is_partial {
                flow_partial_marker(marker, &IndexMap::new())
            } else {
                instantiate_target_marker(marker)
            }
        }
        Value::Reference(r) => flow_reference_marker(r),
        Value::Object(_) => {
            maybe_solidify_value(val)?;
            Ok(val.clone())
        }
        other => {
            let _ = string_map_to_value_map;
            Ok(other.clone())
        }
    })
}

/// Flow `val` with runtime keyword overrides and convert to typed `T`.
pub fn flow_with_kwargs<T: ConfluidValue>(
    val: &Value,
    runtime_kwargs: IndexMap<String, Value>,
    solidify: bool,
) -> Result<T, ConfluidError> {
    let mode = get_policy()?.init;
    let built = with_suppress_solidify(!solidify, || match val {
        Value::Target(marker) => {
            let is_partial = marker.read().unwrap_or_else(|e| e.into_inner()).partial;
            if is_partial {
                flow_partial_marker(marker, &runtime_kwargs)
            } else if runtime_kwargs.is_empty() {
                instantiate_target_marker(marker)
            } else {
                let entry = verify_target_resolvable(marker)?;
                flow_target_internal(marker, &entry, &runtime_kwargs)
            }
        }
        Value::Reference(r) => flow_reference_marker(r),
        other => {
            maybe_solidify_value(other)?;
            Ok(other.clone())
        }
    })?;
    T::from_confluid_field(
        built,
        "flow",
        "result",
        &FieldConstraints::default(),
        mode,
        None,
    )
}

/// Ensure `val` is materialized and cast to concrete Rust type `T` (`confluid.cast` parity).
pub fn cast<T: ConfluidValue>(val: &Value) -> Result<T, ConfluidError> {
    flow_with_kwargs::<T>(val, IndexMap::new(), true)
}
