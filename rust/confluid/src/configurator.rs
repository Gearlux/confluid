//! Post-construction configuration (`configure`, `configure_named`, `configure_from_file`):
//! `to_markers` -> merge config -> `load(Stage::Settled)` -> in-place apply -> post-order `solidify`,
//! returning a `ConfigurationReport`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use loggair::get_logger;

use crate::broadcast::{accepts_key, clear_pass_caches, refuse_if_undeclared};
use crate::dumper::{dumpable_kwargs, to_markers_with_memo};
use crate::engine::{collapse_escapes_in_value, flow_value};
use crate::error::ConfluidError;
use crate::fluid::{LiveOrigin, MapKey, SharedObject, SharedTarget, Value, ValueMap, ValueMapExt};
use crate::loader::{load_with, parse_confluid_yaml, LoadInput, LoadOptions, Stage};
use crate::merger::{deep_merge, expand_dotted_keys, same_marker_target};
use crate::registry::global_registry;
use crate::report::ConfigurationReport;
use crate::resolver::{hoist_marker_placeholders, parse_value, Resolver};
use crate::state::{current_report, with_pass_state};
use crate::traits::{sync_pinned_extra, ConfluidValue};
use crate::validation::{get_policy, ValidationMode};

/// Options for [`configure_with`].
#[derive(Debug, Clone, Default)]
pub struct ConfigureOptions {
    /// Active scope strings (`"debug"`, `"framework=torch"`, etc.).
    pub scopes: Vec<String>,
    /// Optional explicit `${...}` interpolation context.
    pub context: Option<Value>,
}

impl ConfigureOptions {
    /// Set active `scopes`.
    pub fn scopes<I, S>(mut self, scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// Set explicit interpolation `context`.
    pub fn context(mut self, ctx: Value) -> Self {
        self.context = Some(ctx);
        self
    }
}

fn contains_marker(node: &Value) -> bool {
    match node {
        Value::Target(_) | Value::Reference(_) => true,
        Value::Map(m) => m.values().any(contains_marker),
        Value::Seq(items) => items.iter().any(contains_marker),
        _ => false,
    }
}

fn overlay_as_dotted_lines(name: &str, held: &Value, overlay: &Value) -> Option<ValueMap> {
    let Value::Target(held_arc) = held else {
        return None;
    };
    let held_g = held_arc.read().unwrap_or_else(|e| e.into_inner());
    let ov_map: ValueMap = match overlay {
        Value::Target(ov_arc) => {
            let ov_g = ov_arc.read().unwrap_or_else(|e| e.into_inner());
            if held_g.partial != ov_g.partial || !same_marker_target(&held_g.target, &ov_g.target) {
                return None;
            }
            crate::merger::string_map_to_value_map(&ov_g.kwargs)
        }
        Value::Map(m) => m.clone(),
        _ => return None,
    };
    drop(held_g);
    if ov_map.is_empty() {
        return None;
    }

    let mut lines = ValueMap::new();
    fn walk(prefix: &str, map: &ValueMap, lines: &mut ValueMap) -> bool {
        for (raw_k, val) in map {
            let Some(k) = raw_k.as_str() else {
                return false;
            };
            if k.is_empty()
                || k.bytes().all(|b| b.is_ascii_digit())
                || k.chars().any(|c| matches!(c, '.' | '[' | ']' | '*'))
            {
                return false;
            }
            let path = format!("{prefix}.{k}");
            match val {
                Value::Map(sub) if !sub.is_empty() => {
                    if !walk(&path, sub, lines) {
                        return false;
                    }
                }
                Value::Scope(_) => return false,
                other if contains_marker(other) => return false,
                other => {
                    lines.insert(MapKey::Str(path), other.clone());
                }
            }
        }
        true
    }

    if walk(name, &ov_map, &mut lines) {
        Some(lines)
    } else {
        None
    }
}

fn record_named_overlay(
    report: &mut ConfigurationReport,
    obj_val: &Value,
    name: &str,
    overlay: &Value,
) {
    let Value::Object(obj) = obj_val else {
        return;
    };
    let keys: Vec<(String, Value)> = match overlay {
        Value::Target(t) => t
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .kwargs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        Value::Map(m) => m
            .iter()
            .map(|(k, v)| (k.to_key_string(), v.clone()))
            .collect(),
        _ => return,
    };
    let label = format!("{} {name:?}", obj.short_name);
    for (k, v) in keys {
        if accepts_key(&obj.registry_key, &k) {
            report.record_applied(&k, &label, "addressed", &v.short_display(), None, &[]);
        }
    }
}

fn materialize_settled_for_apply(
    val: &Value,
    visited: &mut HashSet<usize>,
    report: &Arc<Mutex<ConfigurationReport>>,
    build: bool,
) -> Result<Value, ConfluidError> {
    match val {
        Value::Target(settled_m) => {
            let live_orig = settled_m
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .live_origin
                .clone();
            match live_orig {
                Some(LiveOrigin::Marker(live_marker)) => {
                    let settled_kw = settled_m
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .kwargs
                        .clone();
                    let mut next_kw = IndexMap::with_capacity(settled_kw.len());
                    for (k, v) in &settled_kw {
                        next_kw.insert(
                            k.clone(),
                            materialize_settled_for_apply(v, visited, report, false)?,
                        );
                    }
                    {
                        let mut g = live_marker.write().unwrap_or_else(|e| e.into_inner());
                        for (k, v) in next_kw {
                            g.kwargs.insert(k, v);
                        }
                    }
                    Ok(Value::Target(live_marker))
                }
                Some(LiveOrigin::Object(live_obj)) => {
                    apply_to_object(&live_obj, settled_m, visited, report)?;
                    Ok(Value::Object(live_obj))
                }
                None => {
                    let is_partial = settled_m.read().unwrap_or_else(|e| e.into_inner()).partial;
                    if is_partial || !build {
                        Ok(Value::Target(settled_m.clone()))
                    } else {
                        flow_value(val, true)
                    }
                }
            }
        }
        Value::Map(m) => {
            let mut out = ValueMap::with_capacity(m.len());
            for (k, v) in m {
                out.insert(
                    k.clone(),
                    materialize_settled_for_apply(v, visited, report, build)?,
                );
            }
            Ok(Value::Map(out))
        }
        Value::Seq(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(materialize_settled_for_apply(it, visited, report, build)?);
            }
            Ok(Value::Seq(out))
        }
        other => Ok(other.clone()),
    }
}

fn tunes_live_child(settled_m: &SharedTarget, current: &Value) -> bool {
    let Value::Object(cur_obj) = current else {
        return false;
    };
    let g = settled_m.read().unwrap_or_else(|e| e.into_inner());
    if g.partial {
        return false;
    }
    if let Some(entry) = global_registry()
        .get_entry(&g.target, None, None)
        .ok()
        .flatten()
    {
        return entry.type_id == Some(cur_obj.type_id) || entry.key == cur_obj.registry_key;
    }
    false
}

fn apply_to_object(
    obj: &SharedObject,
    node: &SharedTarget,
    visited: &mut HashSet<usize>,
    report_arc: &Arc<Mutex<ConfigurationReport>>,
) -> Result<(), ConfluidError> {
    if !visited.insert(obj.raw_ptr) {
        return Ok(());
    }

    let entry_opt = global_registry()
        .get_entry(&obj.registry_key, None, None)
        .ok()
        .flatten();
    let label = obj.short_name.clone();
    let is_eager = entry_opt.as_ref().is_some_and(|e| e.marks.eager);
    let eager_slots: BTreeSet<String> = if is_eager {
        entry_opt
            .as_ref()
            .map(|e| e.slots.iter().map(|s| s.name.to_string()).collect())
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let captured = obj
        .captured_kwargs
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let current_slots_snap = dumpable_kwargs(obj);

    let (settled_kwargs, node_loc) = {
        let g = node.read().unwrap_or_else(|e| e.into_inner());
        (g.kwargs.clone(), g.yaml_loc.clone())
    };

    for (attr, settled_val) in &settled_kwargs {
        let current_opt = {
            let inst = obj.instance.read().unwrap_or_else(|e| e.into_inner());
            inst.get_slot_value(attr)
                .or_else(|| current_slots_snap.get(attr).cloned())
        };

        let final_val = if let Value::Target(settled_child) = settled_val {
            if let Some(Value::Target(cur_marker)) = current_opt.as_ref() {
                // Deferred Partial slot: tune marker in place!
                let child_kw = settled_child
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .kwargs
                    .clone();
                let mut mat_kw = IndexMap::with_capacity(child_kw.len());
                for (ck, cv) in &child_kw {
                    mat_kw.insert(
                        ck.clone(),
                        materialize_settled_for_apply(cv, visited, report_arc, false)?,
                    );
                }
                let mut g = cur_marker.write().unwrap_or_else(|e| e.into_inner());
                for (ck, cv) in mat_kw {
                    g.kwargs.insert(ck, cv);
                }
                continue;
            }
            let live_orig = settled_child
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .live_origin
                .clone();
            if let (Some(LiveOrigin::Object(live_child)), Some(Value::Object(cur_obj))) =
                (&live_orig, current_opt.as_ref())
            {
                if live_child.raw_ptr == cur_obj.raw_ptr {
                    apply_to_object(live_child, settled_child, visited, report_arc)?;
                    continue;
                }
            }
            if let Some(ref cur_val) = current_opt {
                if tunes_live_child(settled_child, cur_val) {
                    if let Value::Object(cur_obj) = cur_val {
                        apply_to_object(cur_obj, settled_child, visited, report_arc)?;
                        continue;
                    }
                }
            }
            let is_part = settled_child
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .partial;
            if is_part {
                settled_val.clone()
            } else {
                flow_value(settled_val, true)?
            }
        } else {
            let mut mv = materialize_settled_for_apply(settled_val, visited, report_arc, true)?;
            if let Some(ref cur) = current_opt {
                if &mv == cur {
                    continue;
                }
            } else if let Some(cap) = captured.get(attr) {
                if &mv == cap {
                    continue;
                }
            }
            // If slot expects non-String scalar and YAML supplied a string override, coerce if appropriate.
            if let Value::Str(ref s) = mv {
                let slot_is_str = entry_opt
                    .as_ref()
                    .and_then(|e| e.slots.iter().find(|sl| sl.name == attr))
                    .is_some_and(|sl| matches!(sl.type_label, "String" | "PathBuf" | "Any"));
                if !slot_is_str {
                    mv = parse_value(s);
                }
            }
            mv
        };

        // Warn / refuse undeclared attribute before setting!
        refuse_if_undeclared(entry_opt.as_ref(), attr, node_loc.as_ref())?;
        let is_declared = entry_opt.as_ref().map_or(true, |e| {
            e.marks.accepts_var_kwargs
                || e.slots.iter().any(|s| s.name == attr)
                || e.marks.broadcast_attrs.iter().any(|b| b == attr)
        });
        if !is_declared {
            let logger = get_logger("confluid.configurator");
            let loc_s = node_loc
                .as_ref()
                .map(crate::error::YamlLoc::at_suffix)
                .unwrap_or_default();
            loggair::warning!(
                logger,
                "{} has no attribute {:?}{} — set as a post-init attribute anyway.",
                label,
                attr,
                loc_s
            );
            report_arc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_failed(attr, &label, "unknown-attribute", None);
        }

        let mut note: Option<String> = None;
        if eager_slots.contains(attr) {
            note = Some("eager-class constructor param — __init__ work not re-run".to_string());
            let logger = get_logger("confluid.configurator");
            loggair::warning!(
                logger,
                "configure(): setting constructor param {:?} on eager class {} — __init__ work will NOT re-run; derived state may be stale",
                attr,
                label
            );
        }

        let init_mode = get_policy()?.init;
        let set_res = {
            let mut inst = obj.instance.write().unwrap_or_else(|e| e.into_inner());
            inst.set_slot_value(attr, final_val.clone(), init_mode, node_loc.as_ref())
        };
        match set_res {
            Ok(true) => {}
            Ok(false) => {
                let wrote_extra = {
                    let mut inst = obj.instance.write().unwrap_or_else(|e| e.into_inner());
                    inst.set_extra_kwarg(attr.clone(), final_val.clone())
                };
                if !wrote_extra {
                    obj.extra_attrs
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(attr.clone(), final_val);
                }
            }
            Err(err) => {
                report_arc
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_failed(attr, &label, "validation", Some(err.to_string()));
                if init_mode == ValidationMode::Strict {
                    return Err(err);
                }
            }
        }

        if let Some(n) = note {
            let mut rg = report_arc.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(applied) = rg.applied.iter_mut().rev().find(|a| {
                a.key == *attr && (a.target == label || a.target.starts_with(&format!("{label} ")))
            }) {
                applied.note = Some(n);
            }
        }
    }

    sync_pinned_extra(obj);
    {
        let mut inst = obj.instance.write().unwrap_or_else(|e| e.into_inner());
        inst.run_solidify()?;
    }
    Ok(())
}

fn parse_config_arg(config: LoadInput) -> Result<Option<ValueMap>, ConfluidError> {
    match config {
        LoadInput::Data(Value::Null) => Ok(None),
        LoadInput::Data(Value::Map(m)) => Ok(Some(m)),
        LoadInput::Data(other) => {
            let logger = get_logger("confluid.configurator");
            loggair::warning!(
                logger,
                "configure(): config is {}, not a mapping; nothing applied",
                other.short_display()
            );
            Ok(None)
        }
        LoadInput::TextOrPath(s) => {
            if s.contains(':') || s.contains('\n') {
                let parsed = parse_confluid_yaml(&s, None)?;
                if let Value::Map(m) = parsed {
                    Ok(Some(m))
                } else {
                    Ok(None)
                }
            } else {
                let logger = get_logger("confluid.configurator");
                loggair::warning!(
                    logger,
                    "configure(): config is a str ({:?}), not a mapping; nothing applied — for a config file path, use configure_from_file()",
                    s
                );
                Ok(None)
            }
        }
        LoadInput::Path(p) => {
            let logger = get_logger("confluid.configurator");
            loggair::warning!(
                logger,
                "configure(): config is a Path ({}), not a mapping; nothing applied — use configure_from_file()",
                p.display()
            );
            Ok(None)
        }
    }
}

/// Core `configure()` implementation accepting positional `instances`, `named` instances, `config`
/// (mapping or YAML text), and [`ConfigureOptions`].
pub fn configure_with(
    instances: &[Value],
    named: &IndexMap<String, Value>,
    config: impl Into<LoadInput>,
    opts: &ConfigureOptions,
) -> Result<ConfigurationReport, ConfluidError> {
    let ambient = current_report();
    let report_arc = ambient
        .clone()
        .unwrap_or_else(|| Arc::new(Mutex::new(ConfigurationReport::new())));

    let Some(raw_map) = parse_config_arg(config.into())? else {
        let out = report_arc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        return Ok(out);
    };

    let mut cfg_val = Value::Map(raw_map);
    hoist_marker_placeholders(&mut cfg_val)?;
    let expanded_initial = expand_dotted_keys(cfg_val.as_map().expect("map"))?;
    let interp_ctx = opts
        .context
        .clone()
        .unwrap_or_else(|| Value::Map(expanded_initial.clone()));
    let resolved_cfg = Resolver::new(interp_ctx)
        .with_report(report_arc.clone())
        .resolve(&Value::Map(expanded_initial), None)?;
    let Value::Map(config_map) = resolved_cfg else {
        let out = report_arc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        return Ok(out);
    };

    // Register unused-tracking candidates.
    {
        let mut rg = report_arc.lock().unwrap_or_else(|e| e.into_inner());
        for (raw_k, v) in &config_map {
            if matches!(v, Value::Scope(_)) {
                continue;
            }
            let ks = raw_k.to_key_string();
            if ks == "*" || ks == "**" {
                if let Value::Map(sub) = v {
                    for (leaf, lv) in sub {
                        if !matches!(lv, Value::Map(_)) {
                            rg.add_config_keys([format!("{ks}.{leaf}")]);
                        }
                    }
                    continue;
                }
            }
            rg.add_config_keys([ks]);
        }
    }

    // 1. Project live objects into an in-memory marker document (`_0`, `_1`, ... + named).
    let mut objects: IndexMap<String, Value> = IndexMap::new();
    for (i, inst) in instances.iter().enumerate() {
        objects.insert(format!("_{i}"), inst.clone());
    }
    for (k, inst) in named {
        objects.insert(k.clone(), inst.clone());
    }

    let mut memo: HashMap<usize, SharedTarget> = HashMap::new();
    let mut document = ValueMap::new();
    for (name, obj_val) in &objects {
        let node = to_markers_with_memo(obj_val, &mut memo);
        if !contains_marker(&node) {
            let logger = get_logger("confluid.configurator");
            loggair::warning!(
                logger,
                "configure(): {} is not #[configurable] and was not built by confluid — skipped",
                obj_val.short_display()
            );
            continue;
        }
        document.insert_str(name.clone(), node);
    }
    if document.is_empty() {
        let out = report_arc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        return Ok(out);
    }

    // 2. Merge config AFTER objects' own keys; flatten named overlays to dotted lines where valid (CD1).
    let expanded_cfg = expand_dotted_keys(&config_map)?;
    let mut addressed = BTreeSet::new();
    let mut merged = document.clone();
    for (mk, v) in &expanded_cfg {
        let k = mk.to_key_string();
        if !document.contains_str(&k) {
            merged.insert(mk.clone(), v.clone());
            continue;
        }
        addressed.insert(k.clone());
        {
            let mut rg = report_arc.lock().unwrap_or_else(|e| e.into_inner());
            record_named_overlay(&mut rg, &objects[&k], &k, v);
        }
        if let Some(lines) = overlay_as_dotted_lines(&k, &document[&MapKey::Str(k.clone())], v) {
            for (lk, lv) in lines {
                merged.insert(lk, lv);
            }
        } else {
            let mut b = ValueMap::new();
            b.insert(mk.clone(), merged[mk].clone());
            let mut o = ValueMap::new();
            o.insert(mk.clone(), v.clone());
            let tuned = deep_merge(&b, &o);
            merged.insert(mk.clone(), tuned[mk].clone());
        }
    }
    {
        let mut rg = report_arc.lock().unwrap_or_else(|e| e.into_inner());
        for raw_k in config_map.keys() {
            let ks = raw_k.to_key_string();
            let head = ks.split('.').next().unwrap_or(&ks);
            if addressed.contains(head) {
                rg.mark_used(&ks);
            }
        }
    }

    // 3. Pass 7 settles the merged document; collapse `$$` -> `$`; 4. Apply in place + post-order solidify.
    clear_pass_caches();
    with_pass_state(None, Some(report_arc.clone()), |_memo| {
        let load_opts = LoadOptions::default()
            .until(Stage::Settled)
            .scopes(opts.scopes.clone());
        let mut settled = load_with(Value::Map(merged), &load_opts)?;
        collapse_escapes_in_value(&mut settled);

        let mut visited = HashSet::new();
        if let Value::Map(ref sm) = settled {
            for doc_k in document.keys() {
                let name = doc_k.to_key_string();
                if let Some(node) = sm.get_str(&name) {
                    if let (Value::Object(ref live_obj), Value::Target(ref settled_m)) =
                        (&objects[&name], node)
                    {
                        apply_to_object(live_obj, settled_m, &mut visited, &report_arc)?;
                    } else {
                        materialize_settled_for_apply(node, &mut visited, &report_arc, true)?;
                    }
                }
            }
        }
        Ok::<(), ConfluidError>(())
    })?;

    let final_report = report_arc.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(final_report)
}

/// Configure a single live `Shared<T>` or `SharedTrait<dyn Tr>` in place from YAML text or a `Value` mapping.
pub fn configure<T: ConfluidValue>(
    instance: &T,
    config: impl Into<LoadInput>,
) -> Result<ConfigurationReport, ConfluidError> {
    configure_with(
        &[instance.to_confluid_value()],
        &IndexMap::new(),
        config,
        &ConfigureOptions::default(),
    )
}

/// Configure named live instances (`{"trainer": trainer.to_confluid_value()}`) in place.
pub fn configure_named(
    named: &IndexMap<String, Value>,
    config: impl Into<LoadInput>,
    opts: &ConfigureOptions,
) -> Result<ConfigurationReport, ConfluidError> {
    configure_with(&[], named, config, opts)
}

/// Load a YAML file at `Stage::Raw` (honoring `include:`/`import:`/`pkg://`) and apply it in place.
pub fn configure_from_file<T: ConfluidValue>(
    instance: &T,
    path: impl AsRef<Path>,
    opts: &ConfigureOptions,
) -> Result<ConfigurationReport, ConfluidError> {
    let raw = load_with(path.as_ref(), &LoadOptions::default().until(Stage::Raw))?;
    configure_with(&[instance.to_confluid_value()], &IndexMap::new(), raw, opts)
}
