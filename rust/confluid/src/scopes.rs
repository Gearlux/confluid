//! Scope resolution (`_scope_` / `_notscope_` / `!scope:` / `!notscope:`), SR16 activation
//! grammar (`parse_scope_arg`), `default_scopes`, `scope_aliases`, dimension discovery, and
//! undeclared bare-scope checks.

use std::collections::{BTreeMap, BTreeSet};

use indexmap::IndexMap;
use loggair::get_logger;
use regex::Regex;

use crate::error::{ConfluidError, YamlLoc};
use crate::fluid::{MapKey, ScopeBlock, Value, ValueMap, ValueMapExt};
use crate::merger::deep_merge;

/// Top-level keys stripped at the end of scope resolution.
pub const METADATA_KEYS: &[&str; 3] = &["scope_aliases", "default_scopes", "scopes"];

/// Parse a single scope activation string (`"debug"` -> `("debug", None)`,
/// `"task=classification"` -> `("task", Some("classification"))`).
///
/// SR16: ONLY `dim` or `dim=value` is accepted; call forms like `KEY(VAL)` or empty strings
/// raise `ConfluidError::Scope`.
pub fn parse_scope_arg(
    arg: &str,
    loc: Option<&YamlLoc>,
) -> Result<(String, Option<String>), ConfluidError> {
    let stripped = arg.trim();
    if stripped.is_empty() {
        return Err(ConfluidError::scope(
            format!("scope activation {arg:?} is empty — expected `dim` or `dim=value`"),
            loc,
        ));
    }
    let valid_re = Regex::new(r"^[\w_.]+\s*(=.*)?$").expect("valid scope regex");
    if !valid_re.is_match(stripped) {
        return Err(ConfluidError::scope(
            format!("scope activation {stripped:?} is not `dim` or `dim=value`"),
            loc,
        ));
    }
    if let Some((k, v)) = stripped.split_once('=') {
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() {
            return Err(ConfluidError::scope(
                format!("scope activation {stripped:?} is not `dim` or `dim=value`"),
                loc,
            ));
        }
        Ok((key.to_string(), Some(val.to_string())))
    } else {
        Ok((stripped.to_string(), None))
    }
}

/// Parse and validate `default_scopes:` from a raw document mapping.
///
/// Must be a list of keyed `"dim=value"` strings; bare boolean names are refused.
pub fn parse_default_scopes(
    value: Option<&Value>,
    loc: Option<&YamlLoc>,
) -> Result<IndexMap<String, String>, ConfluidError> {
    let Some(val) = value else {
        return Ok(IndexMap::new());
    };
    if matches!(val, Value::Null) {
        return Ok(IndexMap::new());
    }
    let Value::Seq(items) = val else {
        return Err(ConfluidError::scope(
            format!(
                "`default_scopes` must be a list of 'dimension=value' strings, got {}. Write it as `default_scopes: [framework=lightning]`.",
                val.short_display()
            ),
            loc,
        ));
    };
    let mut defaults = IndexMap::new();
    for item in items {
        let Value::Str(raw) = item else {
            return Err(ConfluidError::scope(
                format!(
                    "`default_scopes` must be a list of 'dimension=value' strings, got {}.",
                    item.short_display()
                ),
                loc,
            ));
        };
        let (k, opt_v) = parse_scope_arg(raw, loc).map_err(|e| {
            ConfluidError::scope(format!("`default_scopes`: {e}"), loc)
        })?;
        let Some(v) = opt_v else {
            return Err(ConfluidError::scope(
                format!(
                    "`default_scopes` entry {raw:?} names no value: a default names the value a dimension takes when the caller passes none, and a boolean scope (or an alias) has no value to default — nothing the caller passes could switch it off. Write `{k}=<value>`, or use `!notscope:{k}` for a block that is active while `{k}` is unset."
                ),
                loc,
            ));
        };
        defaults.insert(k, v);
    }
    Ok(defaults)
}

/// Public reader returning `{dimension: value}` declared by `default_scopes:` on a raw `Value`.
pub fn default_scopes(config: &Value) -> Result<IndexMap<String, String>, ConfluidError> {
    let Some(map) = config.as_map() else {
        return Ok(IndexMap::new());
    };
    parse_default_scopes(map.get_str("default_scopes"), None)
}

/// Extract `scope_aliases:` from a raw document mapping.
pub fn extract_scope_aliases(
    config: &Value,
    loc: Option<&YamlLoc>,
) -> Result<IndexMap<String, Vec<String>>, ConfluidError> {
    let Some(map) = config.as_map() else {
        return Ok(IndexMap::new());
    };
    let Some(raw) = map.get_str("scope_aliases") else {
        return Ok(IndexMap::new());
    };
    if matches!(raw, Value::Null) {
        return Ok(IndexMap::new());
    }
    let Value::Map(alias_map) = raw else {
        return Err(ConfluidError::scope(
            format!("`scope_aliases` must be a mapping, got {}", raw.short_display()),
            loc,
        ));
    };
    let mut out = IndexMap::new();
    for (k, v) in alias_map {
        let name = k.to_key_string();
        match v {
            Value::Str(s) => {
                out.insert(name, vec![s.clone()]);
            }
            Value::Seq(items) => {
                let mut targets = Vec::with_capacity(items.len());
                for item in items {
                    let Value::Str(s) = item else {
                        return Err(ConfluidError::scope(
                            format!("`scope_aliases.{name}` entries must be strings"),
                            loc,
                        ));
                    };
                    targets.push(s.clone());
                }
                out.insert(name, targets);
            }
            other => {
                return Err(ConfluidError::scope(
                    format!(
                        "`scope_aliases.{name}` must be a string or list of strings, got {}",
                        other.short_display()
                    ),
                    loc,
                ));
            }
        }
    }
    Ok(out)
}

fn expand_hierarchy(scope_name: &str) -> Vec<String> {
    let parts: Vec<&str> = scope_name.split('.').collect();
    (1..=parts.len())
        .map(|i| parts[..i].join("."))
        .collect()
}

fn resolve_aliases(
    requested: &[String],
    aliases: &IndexMap<String, Vec<String>>,
) -> Result<Vec<String>, ConfluidError> {
    let mut resolved = Vec::new();
    let mut seen = BTreeSet::new();

    fn expand(
        name: &str,
        path: &mut Vec<String>,
        aliases: &IndexMap<String, Vec<String>>,
        seen: &mut BTreeSet<String>,
        resolved: &mut Vec<String>,
    ) -> Result<(), ConfluidError> {
        if path.iter().any(|p| p == name) {
            let mut chain = path.clone();
            chain.push(name.to_string());
            return Err(ConfluidError::scope(
                format!("Circular scope alias detected: {}", chain.join(" -> ")),
                None,
            ));
        }
        if seen.contains(name) {
            return Ok(());
        }
        seen.insert(name.to_string());
        if let Some(targets) = aliases.get(name) {
            path.push(name.to_string());
            for t in targets {
                expand(t, path, aliases, seen, resolved)?;
            }
            path.pop();
        } else {
            resolved.push(name.to_string());
        }
        Ok(())
    }

    for r in requested {
        seen.clear();
        let mut path = Vec::new();
        expand(r, &mut path, aliases, &mut seen, &mut resolved)?;
    }
    Ok(resolved)
}

/// Build the post-alias, post-hierarchy `{key: Option<value>}` activation map.
pub fn normalize_active(
    scopes: &[String],
    aliases: &IndexMap<String, Vec<String>>,
    defaults: &IndexMap<String, String>,
) -> Result<IndexMap<String, Option<String>>, ConfluidError> {
    let mut active: IndexMap<String, Option<String>> = IndexMap::new();
    for raw in scopes {
        let (key, value) = parse_scope_arg(raw, None)?;
        if value.is_none() && aliases.contains_key(&key) {
            for expanded in resolve_aliases(std::slice::from_ref(&key), aliases)? {
                for (ek, ev) in [parse_scope_arg(&expanded, None)?] {
                    if let Some(v) = ev {
                        active.insert(ek, Some(v));
                    } else {
                        for h in expand_hierarchy(&ek) {
                            active.insert(h, None);
                        }
                    }
                }
            }
            continue;
        }
        if let Some(val) = value {
            active.insert(key, Some(val));
        } else {
            for h in expand_hierarchy(&key) {
                active.insert(h, None);
            }
        }
    }
    for (k, v) in defaults {
        if !active.contains_key(k) {
            active.insert(k.clone(), Some(v.clone()));
        }
    }
    Ok(active)
}

#[derive(Default)]
struct DimensionScan {
    positive: BTreeMap<String, BTreeSet<String>>,
    negated: BTreeSet<String>,
    boolean_dims: BTreeSet<String>,
    declaration_locs: BTreeMap<String, Vec<String>>,
    declaring_files: Vec<String>,
}

fn walk_dimensions(config: &Value) -> DimensionScan {
    let mut scan = DimensionScan::default();
    fn visit(node: &Value, scan: &mut DimensionScan) {
        match node {
            Value::Scope(sb) => {
                if let Some(ref loc) = sb.yaml_loc {
                    if let Some(ref f) = loc.file {
                        if !f.starts_with('<') && !scan.declaring_files.contains(f) {
                            scan.declaring_files.push(f.clone());
                        }
                    }
                }
                for (key, value) in &sb.dims {
                    match value {
                        None => {
                            scan.boolean_dims.insert(key.clone());
                        }
                        Some(v) => {
                            let set = scan.positive.entry(key.clone()).or_default();
                            if sb.negate {
                                scan.negated.insert(key.clone());
                            } else {
                                set.insert(v.clone());
                                if let Some(ref loc) = sb.yaml_loc {
                                    scan.declaration_locs
                                        .entry(key.clone())
                                        .or_default()
                                        .push(loc.format_short());
                                }
                            }
                        }
                    }
                }
                visit(&sb.contents, scan);
            }
            Value::Map(m) => {
                for v in m.values() {
                    visit(v, scan);
                }
            }
            Value::Seq(items) => {
                for item in items {
                    visit(item, scan);
                }
            }
            Value::Target(t) => {
                let guard = t.read().unwrap_or_else(|e| e.into_inner());
                for v in guard.kwargs.values() {
                    visit(v, scan);
                }
            }
            _ => {}
        }
    }
    visit(config, &mut scan);
    scan
}

/// Return every keyed scope dimension mapped to its positive selectable values.
/// Negation-only dimensions map to an empty set.
pub fn discover_dimension_values(config: &Value) -> BTreeMap<String, BTreeSet<String>> {
    walk_dimensions(config).positive
}

/// Return the set of keyed scope dimension names appearing anywhere in `config`.
pub fn discover_dimensions(config: &Value) -> BTreeSet<String> {
    walk_dimensions(config).positive.into_keys().collect()
}

/// Return every boolean scope name appearing anywhere in `config`.
pub fn discover_boolean_scopes(config: &Value) -> BTreeSet<String> {
    walk_dimensions(config).boolean_dims
}

/// Accumulator gathered across alternating scope/include passes (§1 amendment).
#[derive(Debug, Clone, Default)]
pub struct DeclaredScopes {
    /// Names a bare activation may switch on (boolean scopes + keyed dimension names).
    pub names: BTreeSet<String>,
    /// Formatted choices listed in error messages (`boolean` + `dim=val`).
    pub listed: BTreeSet<String>,
    /// Files declaring scope blocks, in first-seen order.
    pub files: Vec<String>,
}

impl DeclaredScopes {
    /// Gather declarations from `config` before resolving its blocks.
    pub fn add(&mut self, config: &Value) {
        let scan = walk_dimensions(config);
        self.names.extend(scan.boolean_dims.iter().cloned());
        self.names.extend(scan.positive.keys().cloned());
        self.listed.extend(scan.boolean_dims);
        for (k, vals) in scan.positive {
            for v in vals {
                self.listed.insert(format!("{k}={v}"));
            }
        }
        for f in scan.declaring_files {
            if !self.files.contains(&f) {
                self.files.push(f);
            }
        }
    }
}

/// Refuse any bare `--scope name` activation that no block, alias, or ancestor declares.
pub fn refuse_undeclared_bare_scopes(
    requested: &[String],
    declared: &DeclaredScopes,
    aliases: &IndexMap<String, Vec<String>>,
    source: Option<&str>,
) -> Result<(), ConfluidError> {
    for raw in requested {
        let (name, value) = parse_scope_arg(raw, None)?;
        if value.is_some() || aliases.contains_key(&name) {
            continue;
        }
        if expand_hierarchy(&name)
            .iter()
            .any(|each| declared.names.contains(each))
        {
            continue;
        }
        let fallback_files = declared.files.join(", ");
        let where_label = source
            .or_else(|| {
                if fallback_files.is_empty() {
                    None
                } else {
                    Some(fallback_files.as_str())
                }
            })
            .unwrap_or("the document");
        if !declared.listed.is_empty() {
            let listed: Vec<&str> = declared.listed.iter().map(String::as_str).collect();
            return Err(ConfluidError::scope(
                format!(
                    "No scope block declares {name:?} (the scopes of {where_label}: {})",
                    listed.join(", ")
                ),
                None,
            ));
        }
        return Err(ConfluidError::scope(
            format!("No scope block declares {name:?} ({where_label} declares no scope)"),
            None,
        ));
    }
    Ok(())
}

fn check_active_values_are_declared(
    config: &Value,
    active: &IndexMap<String, Option<String>>,
) -> Result<(), ConfluidError> {
    if active.is_empty() {
        return Ok(());
    }
    let scan = walk_dimensions(config);
    for (key, value) in active {
        if scan.negated.contains(key) {
            continue;
        }
        let Some(pos_vals) = scan.positive.get(key) else {
            continue;
        };
        if pos_vals.is_empty() {
            continue;
        }
        if value.is_none() && scan.boolean_dims.contains(key) {
            continue;
        }
        let known: Vec<&str> = pos_vals.iter().map(String::as_str).collect();
        let locs = scan
            .declaration_locs
            .get(key)
            .map(|v| format!(" (declared at {})", v.join(", ")))
            .unwrap_or_default();
        match value {
            None => {
                return Err(ConfluidError::scope(
                    format!(
                        "{key} is a KEYED dimension — a bare activation selects nothing. This document declares {key} with: {}{locs}; write {key}=<value>.",
                        known.join(", ")
                    ),
                    None,
                ));
            }
            Some(v) if !pos_vals.contains(v) => {
                return Err(ConfluidError::scope(
                    format!(
                        "No scope block matches {key}={v:?}. This document declares {key} with: {}{locs}. Either use one of those values, or add a `_scope_: {{{key}: {v}}}` block.",
                        known.join(", ")
                    ),
                    None,
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn is_block_active(block: &ScopeBlock, active: &IndexMap<String, Option<String>>) -> bool {
    let matched = block.dims.iter().all(|(k, v)| match v {
        None => active.contains_key(k),
        Some(expected) => active.get(k).and_then(Option::as_deref) == Some(expected.as_str()),
    });
    if block.negate {
        !matched
    } else {
        matched
    }
}

fn splice_key(out: &mut ValueMap, key: MapKey, value: Value) {
    if !out.contains_key(&key) {
        out.insert(key, value);
        return;
    }
    let existing = out.shift_remove(&key).expect("key present");
    let merged = if key.as_str() == Some("include") {
        let mut items = match existing {
            Value::Seq(v) => v,
            other => vec![other],
        };
        match value {
            Value::Seq(v) => items.extend(v),
            other => items.push(other),
        }
        Value::Seq(items)
    } else {
        let mut base = ValueMap::new();
        base.insert(key.clone(), existing);
        let mut ov = ValueMap::new();
        ov.insert(key.clone(), value);
        let mut res = deep_merge(&base, &ov);
        res.shift_remove(&key).expect("merged key")
    };
    out.insert(key, merged);
}

fn resolve_dict(
    map: &ValueMap,
    active: &IndexMap<String, Option<String>>,
) -> Result<ValueMap, ConfluidError> {
    let mut out = ValueMap::with_capacity(map.len());
    for (k, v) in map {
        if let Value::Scope(sb) = v {
            if is_block_active(sb, active) {
                match &*sb.contents {
                    Value::Null => {}
                    Value::Map(inner_map) => {
                        let resolved_inner = resolve_dict(inner_map, active)?;
                        for (bk, bv) in resolved_inner {
                            splice_key(&mut out, bk, bv);
                        }
                    }
                    other => {
                        return Err(ConfluidError::scope(
                            format!(
                                "Scope block under key '{k}' has a non-mapping body ({}), but a block spliced into a mapping must carry a mapping body (its keys are what get spliced).",
                                other.short_display()
                            ),
                            sb.yaml_loc.as_ref(),
                        ));
                    }
                }
            }
            continue;
        }
        let resolved_v = resolve_value(v, active)?;
        splice_key(&mut out, k.clone(), resolved_v);
    }
    Ok(out)
}

fn resolve_list(
    items: &[Value],
    active: &IndexMap<String, Option<String>>,
) -> Result<Vec<Value>, ConfluidError> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Value::Scope(sb) = item {
            if is_block_active(sb, active) {
                let resolved = resolve_value(&sb.contents, active)?;
                match resolved {
                    Value::Seq(sub_items) => out.extend(sub_items),
                    other => out.push(other),
                }
            }
            continue;
        }
        out.push(resolve_value(item, active)?);
    }
    Ok(out)
}

fn resolve_value(
    value: &Value,
    active: &IndexMap<String, Option<String>>,
) -> Result<Value, ConfluidError> {
    match value {
        Value::Map(m) => Ok(Value::Map(resolve_dict(m, active)?)),
        Value::Seq(items) => Ok(Value::Seq(resolve_list(items, active)?)),
        Value::Target(target_arc) => {
            // Mutate marker kwargs in place so shared marker identity survives scope resolution!
            let current_vm = {
                let g = target_arc.read().unwrap_or_else(|e| e.into_inner());
                crate::merger::string_map_to_value_map(&g.kwargs)
            };
            let resolved_vm = resolve_dict(&current_vm, active)?;
            {
                let mut g = target_arc.write().unwrap_or_else(|e| e.into_inner());
                g.kwargs = crate::merger::value_map_to_string_map(resolved_vm);
            }
            Ok(Value::Target(target_arc.clone()))
        }
        Value::Scope(sb) => {
            if is_block_active(sb, active) {
                resolve_value(&sb.contents, active)
            } else {
                Ok(Value::Null)
            }
        }
        other => Ok(other.clone()),
    }
}

/// Resolve all `ScopeBlock` nodes in `config` against `active`, stripping `METADATA_KEYS` at the root.
pub fn resolve_scopes(
    config: &Value,
    active: &IndexMap<String, Option<String>>,
) -> Result<Value, ConfluidError> {
    let logger = get_logger("confluid.scopes");
    loggair::debug!(logger, "Resolving scopes: {:?}", active);
    check_active_values_are_declared(config, active)?;
    let mut resolved = resolve_value(config, active)?;
    if let Value::Map(ref mut m) = resolved {
        for meta in METADATA_KEYS {
            m.remove_str(meta);
        }
    }
    Ok(resolved)
}
