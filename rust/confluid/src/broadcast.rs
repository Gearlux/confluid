//! Pass-7 broadcast scanner (`KeyScope`, `View`, `scan_view`, `prepare_kwargs`,
//! `splice_kwargs_at_slot`, `merge_bare_pool_into_kwargs`, `dict_at_slot_kind`, and public
//! settability predicates `accepts_key`, `accepts_broadcast`, `accepts_any_key`, `declares_key`).
//!
//! Pure layer: materializes nothing and imports nothing from `engine` or `loader`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use indexmap::IndexMap;
use loggair::get_logger;

use crate::error::{ConfluidError, YamlLoc};
use crate::fluid::{dotted_positions_of, MapKey, SharedTarget, TargetMarker, Value, ValueMap};
use crate::merger::{expand_dotted_mapping, shallow_merge_maps, string_map_to_value_map};
use crate::registry::{global_registry, RegistryEntry};
use crate::state::{current_context, current_report, refresh_log_gates, trace_enabled};
use crate::traits::BroadcastPolicy;

/// Origin label emitted by `**` glob riders.
pub const ORIGIN_RIDER: &str = "glob '**'";
/// Origin label emitted by `*` 1-level glob blocks.
pub const ORIGIN_GLOB_ONE: &str = "glob '*'";

/// Broadcast scope tag on each entry in a [`View`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyScope {
    /// Unaddressed bare key (`**.key`): cascades to every accepting node in the subtree.
    #[default]
    Bare,
    /// Addressed value delivered to a node (stays visible for ordering and `!ref:` only).
    Exact,
    /// One-level routing block (`Trainer: {opt: {lr: ...}}` or `*` glob), spent at the next boundary.
    Strict,
    /// Attribute-recursion delivery to a live child (`configure()` path).
    Addressed,
}

impl KeyScope {
    /// Lowercase string label for debug override logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bare => "bare",
            Self::Exact => "exact",
            Self::Strict => "strict",
            Self::Addressed => "addressed",
        }
    }
}

/// Ordered config view carrying per-key [`KeyScope`] tags and call-scoped `beaten_per_slot`.
#[derive(Debug, Clone, Default)]
pub struct View {
    /// Ordered entries.
    pub entries: IndexMap<String, Value>,
    /// Per-key scope tags (absent => `KeyScope::Bare`).
    pub scopes: BTreeMap<String, KeyScope>,
    /// Per slot, cascade keys out-positioned by a delivering block (C2). Not inherited on `copy_view`.
    pub beaten_per_slot: BTreeMap<String, BTreeSet<String>>,
}

impl View {
    /// Construct an empty `View`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct an all-`Bare` `View` from a `ValueMap`.
    pub fn from_value_map(map: &ValueMap) -> Self {
        let mut entries = IndexMap::with_capacity(map.len());
        for (k, v) in map {
            entries.insert(k.to_key_string(), v.clone());
        }
        Self {
            entries,
            scopes: BTreeMap::new(),
            beaten_per_slot: BTreeMap::new(),
        }
    }

    /// Copy entries and `scopes` without inheriting `beaten_per_slot`.
    pub fn copy_view(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            scopes: self.scopes.clone(),
            beaten_per_slot: BTreeMap::new(),
        }
    }

    /// Scope of `key` (`KeyScope::Bare` when untagged).
    #[inline]
    pub fn scope_of(&self, key: &str) -> KeyScope {
        self.scopes.get(key).copied().unwrap_or(KeyScope::Bare)
    }

    /// Assign `key` (keeping existing position if present) with `scope`.
    pub fn set(&mut self, key: impl Into<String>, value: Value, scope: KeyScope) {
        let k = key.into();
        if let Some(prev) = self.entries.get(&k) {
            if prev != &value {
                let prev_scope = self.scope_of(&k);
                let s_str = scope.as_str();
                let article = if matches!(
                    s_str.as_bytes().first(),
                    Some(b'a' | b'e' | b'i' | b'o' | b'u')
                ) {
                    "an"
                } else {
                    "a"
                };
                let logger = get_logger("confluid.broadcast");
                loggair::debug!(
                    logger,
                    "override: {:?} {} -> {} ({} value replaced by {} {} one; document order decides — the later spec wins)",
                    k,
                    prev.short_display(),
                    value.short_display(),
                    prev_scope.as_str(),
                    article,
                    s_str
                );
            }
        }
        self.entries.insert(k.clone(), value);
        if scope == KeyScope::Bare {
            self.scopes.remove(&k);
        } else {
            self.scopes.insert(k, scope);
        }
    }

    /// Remove `key` (and its scope tag), preserving remaining entry order.
    pub fn pop(&mut self, key: &str) -> Option<Value> {
        self.scopes.remove(key);
        self.entries.shift_remove(key)
    }

    /// Convert to a `Value` (`Value::Map`) for lookup helpers.
    pub fn to_value(&self) -> Value {
        let mut m = ValueMap::with_capacity(self.entries.len());
        for (k, v) in &self.entries {
            m.insert(MapKey::Str(k.clone()), v.clone());
        }
        Value::Map(m)
    }
}

/// Clear per-pass caches and refresh `TRACE` log gates.
pub fn clear_pass_caches() {
    refresh_log_gates();
}

/// True for `*` and `**` glob routing keys.
#[inline]
pub fn is_glob_key(key: &str) -> bool {
    key == "*" || key == "**"
}

/// Report used-key spelling for a scanner emission (`**.key`, `*.key`, or `key`).
pub fn mark_used_key(key: &str, origin: &str) -> String {
    if origin == ORIGIN_RIDER {
        format!("**.{key}")
    } else if origin == ORIGIN_GLOB_ONE {
        format!("*.{key}")
    } else {
        key.to_string()
    }
}

/// Classifier for what a mapping addressed at a slot means (`"marker"`, `"configurable"`, `"assign"`, `"opaque"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictAtSlotKind {
    /// `Target` / `PartialClass` marker: tune it.
    Marker,
    /// Live `@configurable` instance: walk into it.
    Configurable,
    /// Plain data (`Map`, `Seq`, scalar, `Null`) or absent: assign.
    Assign,
    /// Unresolved `Reference`: refuse loudly.
    Opaque,
}

/// Classify what `existing` holds for dict-at-slot dispatch (§15).
pub fn dict_at_slot_kind(existing: Option<&Value>) -> DictAtSlotKind {
    match existing {
        None
        | Some(
            Value::Null
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Float(_)
            | Value::Str(_)
            | Value::Seq(_)
            | Value::Map(_),
        ) => DictAtSlotKind::Assign,
        Some(Value::Target(_)) => DictAtSlotKind::Marker,
        Some(Value::Object(_)) => DictAtSlotKind::Configurable,
        Some(Value::Reference(_) | Value::Scope(_)) => DictAtSlotKind::Opaque,
    }
}

/// True when `container` is a 1-level `Seq` or `Map` holding `marker` by `Arc` pointer identity.
pub fn holds_marker(container: &Value, marker: &SharedTarget) -> bool {
    match container {
        Value::Seq(items) => items.iter().any(|item| match item {
            Value::Target(t) => Arc::ptr_eq(t, marker),
            _ => false,
        }),
        Value::Map(map) => map.values().any(|item| match item {
            Value::Target(t) => Arc::ptr_eq(t, marker),
            _ => false,
        }),
        _ => false,
    }
}

/// Tune a copy of `existing` marker with `mapping` (recursing when a nested slot holds a `TargetMarker`).
pub fn tune_marker(existing: &SharedTarget, mapping: &ValueMap) -> SharedTarget {
    let guard = existing.read().unwrap_or_else(|e| e.into_inner());
    let mut merged = guard.kwargs.clone();
    for (mk, mv) in mapping {
        let key = mk.to_key_string();
        let next_val = match (merged.get(&key), mv) {
            (Some(Value::Target(held_target)), Value::Map(sub_map)) => {
                Value::Target(tune_marker(held_target, sub_map))
            }
            _ => mv.clone(),
        };
        merged.insert(key, next_val);
    }
    Arc::new(std::sync::RwLock::new(TargetMarker {
        target: guard.target.clone(),
        partial: guard.partial,
        kwargs: merged,
        yaml_loc: guard.yaml_loc.clone(),
        addressed_keys: guard.addressed_keys.clone(),
        order_resolved: guard.order_resolved,
        late_bare_keys: guard.late_bare_keys.clone(),
        dotted_out_positioned: guard.dotted_out_positioned.clone(),
        live_origin: guard.live_origin.clone(),
    }))
}

/// Stamp every kwarg written by `block` into `tuned` (at any depth) with `keys_before` (BC1 / BC4).
pub fn stamp_block_positions(
    tuned: &SharedTarget,
    block: &ValueMap,
    keys_before: &BTreeSet<String>,
) {
    let mut guard = tuned.write().unwrap_or_else(|e| e.into_inner());
    for (mk, mv) in block {
        let Some(k) = mk.as_str() else {
            continue;
        };
        if is_glob_key(k) {
            continue;
        }
        if let (Some(Value::Target(child_t)), Value::Map(sub_m)) =
            (guard.kwargs.get(k).cloned(), mv)
        {
            stamp_block_positions(&child_t, sub_m, keys_before);
        } else {
            guard
                .dotted_out_positioned
                .insert(k.to_string(), keys_before.clone());
        }
    }
}

fn resolve_entry_non_strict(spec: &str) -> Option<RegistryEntry> {
    let ctx = current_context();
    global_registry()
        .get_entry(spec, ctx.as_deref(), None)
        .ok()
        .flatten()
}

fn acceptable_keys_for_entry(entry: Option<&RegistryEntry>) -> Option<BTreeSet<String>> {
    let entry = entry?;
    if entry.marks.accepts_var_kwargs && entry.marks.broadcast != BroadcastPolicy::Declared {
        if trace_enabled() {
            let logger = get_logger("confluid.broadcast");
            loggair::trace!(
                logger,
                "accept-list unknown for {} (**kwargs constructor) — bare broadcasts are unfiltered for this class",
                entry.key
            );
        }
        return None;
    }
    let mut keys: BTreeSet<String> = entry.slots.iter().map(|s| s.name.to_string()).collect();
    for b in &entry.marks.broadcast_attrs {
        keys.insert(b.clone());
    }
    Some(keys)
}

fn broadcast_blocked_for_entry(entry: Option<&RegistryEntry>) -> Option<BTreeSet<String>> {
    let Some(entry) = entry else {
        return Some(BTreeSet::new());
    };
    if entry.marks.broadcast == BroadcastPolicy::None {
        return None; // None => block everything!
    }
    let blocked: BTreeSet<String> = entry
        .slots
        .iter()
        .filter(|s| s.no_broadcast)
        .map(|s| s.name.to_string())
        .collect();
    Some(blocked)
}

fn param_kinds_for_entry(entry: Option<&RegistryEntry>) -> BTreeMap<String, Option<&'static str>> {
    let Some(entry) = entry else {
        return BTreeMap::new();
    };
    entry
        .slots
        .iter()
        .map(|s| (s.name.to_string(), s.container_kind))
        .collect()
}

fn same_resolved_target(fluid_target: &str, receiver_entry: Option<&RegistryEntry>) -> bool {
    let Some(rec) = receiver_entry else {
        return false;
    };
    if fluid_target == rec.key {
        return true;
    }
    if let Some(other) = resolve_entry_non_strict(fluid_target) {
        return other.key == rec.key;
    }
    false
}

/// Refuse when `target` is declared `strict_attrs = true` and `key` is undeclared.
pub fn refuse_if_undeclared(
    entry: Option<&RegistryEntry>,
    key: &str,
    loc: Option<&YamlLoc>,
) -> Result<(), ConfluidError> {
    let Some(e) = entry else {
        return Ok(());
    };
    if !e.marks.strict_attrs {
        return Ok(());
    }
    let Some(acceptable) = acceptable_keys_for_entry(Some(e)) else {
        return Ok(()); // `**kwargs` target accepts everything
    };
    if acceptable.contains(key) {
        return Ok(());
    }
    let known = if acceptable.is_empty() {
        "(nothing)".to_string()
    } else {
        acceptable.into_iter().collect::<Vec<_>>().join(", ")
    };
    Err(ConfluidError::config(
        format!(
            "{} has no attribute {key:?} and is declared strict_attrs=True, so it will not be set as a post-init attribute. {} declares: {known}.",
            e.name, e.name
        ),
        loc,
    ))
}

/// True if `key` can set an attribute on `target_spec` when addressed explicitly.
pub fn accepts_key(target_spec: &str, key: &str) -> bool {
    let Some(entry) = resolve_entry_non_strict(target_spec) else {
        return false;
    };
    match acceptable_keys_for_entry(Some(&entry)) {
        None => true,
        Some(set) => set.contains(key),
    }
}

/// True if a bare (unaddressed) `key` may cascade onto `target_spec`.
pub fn accepts_broadcast(target_spec: &str, key: &str) -> bool {
    let Some(entry) = resolve_entry_non_strict(target_spec) else {
        return false;
    };
    let acceptable = acceptable_keys_for_entry(Some(&entry));
    if let Some(ref set) = acceptable {
        if !set.contains(key) {
            return false;
        }
    }
    let Some(blocked) = broadcast_blocked_for_entry(Some(&entry)) else {
        return false;
    };
    !blocked.contains(key)
}

/// True if `target_spec` has no closed accept-list (`#[confluid(extra_kwargs)]` without `broadcast="declared"`).
pub fn accepts_any_key(target_spec: &str) -> bool {
    let Some(entry) = resolve_entry_non_strict(target_spec) else {
        return false;
    };
    acceptable_keys_for_entry(Some(&entry)).is_none()
}

/// True if `target_spec` explicitly declares `key` (excluding `#[confluid(extra_kwargs)]`).
pub fn declares_key(target_spec: &str, key: &str) -> bool {
    let Some(entry) = resolve_entry_non_strict(target_spec) else {
        return false;
    };
    entry.slots.iter().any(|s| s.name == key)
        || entry.marks.broadcast_attrs.iter().any(|b| b == key)
}

/// Delivery mode inside `scan_view`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Named block / own kwargs / attr recursion.
    Addressed,
    /// `*` 1-level glob block.
    GlobOne,
    /// `**` floating rider block.
    Rider,
}

/// Receiver predicates describing the node consuming a [`View`].
pub struct Receiver {
    /// Display/spelled class name.
    pub cls_name: String,
    /// Names matching top-level/parent blocks (`cls_name` + registered short name).
    pub block_names: BTreeSet<String>,
    /// Names matching inner blocks (`cls_name` + `instance_name`).
    pub inner_names: BTreeSet<String>,
    /// Resolved instance name (`name` kwarg or ctor default `name`).
    pub instance_name: Option<String>,
    /// Resolved registry entry, if registered.
    pub entry: Option<RegistryEntry>,
    /// Closed accept-list, or `None` for accept-everything.
    pub acceptable: Option<BTreeSet<String>>,
    /// Blocked broadcast keys, or `None` for `broadcast = false`.
    pub blocked: Option<BTreeSet<String>>,
    /// Per-slot container kinds (`"dict"` / `"list"`).
    pub param_kinds: BTreeMap<String, Option<&'static str>>,
}

impl Receiver {
    /// Build a `Receiver` for a `TargetMarker` being materialized.
    pub fn for_target(cls_name_raw: &str, own_kwargs: &IndexMap<String, Value>) -> Self {
        let cls_name = cls_name_raw
            .strip_suffix("()")
            .unwrap_or(cls_name_raw)
            .to_string();
        let entry = resolve_entry_non_strict(&cls_name);
        let mut instance_name = match own_kwargs.get("name") {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        };
        if instance_name.is_none() {
            if let Some(ref e) = entry {
                if let Some(slot) = e.slots.iter().find(|s| s.name == "name") {
                    if let Some(dfn) = slot.default_value {
                        if let Value::Str(s) = dfn() {
                            instance_name = Some(s);
                        }
                    }
                }
            }
        }
        let acceptable = acceptable_keys_for_entry(entry.as_ref());
        let blocked = broadcast_blocked_for_entry(entry.as_ref());
        let param_kinds = param_kinds_for_entry(entry.as_ref());

        let mut block_names = BTreeSet::new();
        if !cls_name.is_empty() {
            block_names.insert(cls_name.clone());
        }
        if let Some(ref e) = entry {
            if !e.name.is_empty() {
                block_names.insert(e.name.clone());
                // a name given as a dotted path (a twin named by its Python class's path) also
                // answers to its last part, as Python's `__name__` does
                if let Some((_, bare)) = e.name.rsplit_once('.') {
                    if !bare.is_empty() {
                        block_names.insert(bare.to_string());
                    }
                }
            }
        }

        let mut inner_names = BTreeSet::new();
        if !cls_name.is_empty() {
            inner_names.insert(cls_name.clone());
        }
        if let Some(ref e) = entry {
            if !e.name.is_empty() {
                inner_names.insert(e.name.clone());
            }
        }
        if let Some(ref inst) = instance_name {
            if !inst.is_empty() {
                inner_names.insert(inst.clone());
            }
        }

        Self {
            cls_name: entry
                .as_ref()
                .map_or_else(|| cls_name.clone(), |e| e.name.clone()),
            block_names,
            inner_names,
            instance_name,
            entry,
            acceptable,
            blocked,
            param_kinds,
        }
    }

    /// Value-aware acceptance check.
    pub fn accepts_value(&self, k: &str, v: &Value) -> bool {
        match v {
            Value::Target(t) => {
                let Some(ref acc) = self.acceptable else {
                    return false;
                };
                if !acc.contains(k) {
                    return false;
                }
                let tgt_str = t.read().unwrap_or_else(|e| e.into_inner()).target.clone();
                !same_resolved_target(&tgt_str, self.entry.as_ref())
            }
            Value::Reference(_) => {
                let Some(ref acc) = self.acceptable else {
                    return false;
                };
                acc.contains(k)
            }
            Value::Map(_) => {
                if self.param_kinds.get(k).copied().flatten() == Some("dict") {
                    return self.acceptable.as_ref().map_or(true, |acc| acc.contains(k));
                }
                false
            }
            Value::Seq(_) => {
                if self.param_kinds.get(k).copied().flatten() == Some("list") {
                    return self.acceptable.as_ref().map_or(true, |acc| acc.contains(k));
                }
                false
            }
            _ => self.acceptable.as_ref().map_or(true, |acc| acc.contains(k)),
        }
    }

    /// Whether a mapping at `k` is a slot value (rather than routing for children).
    pub fn dict_slot(&self, k: &str, delivery: Delivery) -> bool {
        let Some(ref acc) = self.acceptable else {
            return false;
        };
        if !acc.contains(k) {
            return false;
        }
        if delivery != Delivery::Addressed {
            return self.blocked.as_ref().is_some_and(|blk| !blk.contains(k));
        }
        true
    }

    /// Whether a dict in own kwargs is child routing rather than an own value.
    pub fn own_dict_routes(&self, k: &str) -> bool {
        self.acceptable.as_ref().is_some_and(|acc| !acc.contains(k))
    }

    /// Skip same-target Fluid markers in bare context so we never self-loop.
    pub fn skip_bare_value(&self, v: &Value) -> bool {
        if let Value::Target(t) = v {
            let tgt_str = t.read().unwrap_or_else(|e| e.into_inner()).target.clone();
            return same_resolved_target(&tgt_str, self.entry.as_ref());
        }
        false
    }
}

fn instance_name_of_marker(marker: &SharedTarget) -> Option<String> {
    let guard = marker.read().unwrap_or_else(|e| e.into_inner());
    if let Some(Value::Str(s)) = guard.kwargs.get("name") {
        return Some(s.clone());
    }
    if let Some(entry) = resolve_entry_non_strict(&guard.target) {
        if let Some(slot) = entry.slots.iter().find(|s| s.name == "name") {
            if let Some(dfn) = slot.default_value {
                if let Value::Str(s) = dfn() {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// Expand dotted keys inside a block or marker-kwargs mapping (in-block policy: share leaves by ref, shallow merge).
pub fn expand_block_keys(block: &ValueMap) -> Result<ValueMap, ConfluidError> {
    let has_dot = block
        .keys()
        .any(|k| k.as_str().is_some_and(|s| s.contains('.')));
    if !has_dot {
        return Ok(block.clone());
    }
    expand_dotted_mapping(block, &Clone::clone, &shallow_merge_maps, false)
}

/// Document position of every scalar a cascade could deliver (bare keys + `**`-rider scalars at the rider's index).
pub fn cascade_scalar_positions(view: &View) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for (i, (k, v)) in view.entries.iter().enumerate() {
        if view.scope_of(k) != KeyScope::Bare {
            continue;
        }
        if k == "**" {
            if let Value::Map(m) = v {
                for (gk, gv) in m {
                    if !matches!(gv, Value::Map(_)) {
                        out.insert(gk.to_key_string(), i);
                    }
                }
            }
        } else if !is_glob_key(k) && !matches!(v, Value::Map(_)) {
            out.insert(k.clone(), i);
        }
    }
    out
}

/// For each dict-valued kwarg, compute cascade keys positioned AFTER it in `child_ctx`.
pub fn late_bare_keys_per_slot(
    child_ctx: &View,
    kwargs: &IndexMap<String, Value>,
) -> BTreeMap<String, BTreeSet<String>> {
    let slots: Vec<&String> = kwargs
        .iter()
        .filter_map(|(k, v)| {
            if matches!(v, Value::Map(_)) && !is_glob_key(k) && child_ctx.entries.contains_key(k) {
                Some(k)
            } else {
                None
            }
        })
        .collect();
    if slots.is_empty() {
        return BTreeMap::new();
    }
    let positions = cascade_scalar_positions(child_ctx);
    let mut out = BTreeMap::new();
    for slot in slots {
        let Some(slot_idx) = child_ctx.entries.get_index_of(slot.as_str()) else {
            continue;
        };
        let late: BTreeSet<String> = positions
            .iter()
            .filter_map(|(k, &idx)| {
                if idx > slot_idx {
                    Some(k.clone())
                } else {
                    None
                }
            })
            .collect();
        out.insert(slot.clone(), late);
    }
    out
}

fn merge_rider_maps(prev: Option<&Value>, new_map: &ValueMap) -> ValueMap {
    match prev {
        Some(Value::Map(p)) => shallow_merge_maps(p, new_map),
        _ => new_map.clone(),
    }
}

fn spent_at_boundary(key: &str, value: &Value, scope: KeyScope) -> bool {
    scope == KeyScope::Strict || (key == "*" && matches!(value, Value::Map(_)))
}

/// Build the receiver's child `View`, replacing `parent_context[self_key]` with `kwargs` at the
/// same document position and honoring BC12 wrapper shields.
pub fn splice_kwargs_at_slot(
    parent_context: &View,
    self_key: Option<&str>,
    kwargs: &View,
    receiver_spec: Option<&str>,
) -> View {
    let acceptable = receiver_spec
        .and_then(resolve_entry_non_strict)
        .and_then(|e| acceptable_keys_for_entry(Some(&e)));

    let parent_wins = |kk: &str, kv: &Value| -> bool {
        if kk == "**" {
            return false;
        }
        if !parent_context.entries.contains_key(kk) {
            return false;
        }
        if Some(kk) == self_key {
            return false;
        }
        if matches!(kv, Value::Reference(_)) {
            return true;
        }
        match &acceptable {
            None => true,
            Some(acc) => acc.contains(kk),
        }
    };

    let mut out = View::new();

    let emit_parent = |out: &mut View, k: &str, v: &Value| {
        let scope = parent_context.scope_of(k);
        if spent_at_boundary(k, v, scope) {
            return;
        }
        let val = if k == "**" {
            if let Value::Map(m) = v {
                Value::Map(merge_rider_maps(out.entries.get("**"), m))
            } else {
                v.clone()
            }
        } else {
            v.clone()
        };
        out.set(k.to_string(), val, scope);
    };

    let emit_merged = |out: &mut View, kk: &str, kv: &Value| {
        let val = if kk == "**" {
            if let Value::Map(m) = kv {
                Value::Map(merge_rider_maps(out.entries.get("**"), m))
            } else {
                kv.clone()
            }
        } else {
            kv.clone()
        };
        let sc = kwargs.scope_of(kk);
        out.pop(kk);
        out.set(kk.to_string(), val, sc);
    };

    let shield_glob_rider = |out: &mut View| {
        let Some(ref acc) = acceptable else {
            return;
        };
        let Some(Value::Map(rider)) = out.entries.get("**").cloned() else {
            return;
        };
        let mut replacements = ValueMap::new();
        for (kk, kv) in &kwargs.entries {
            if rider.contains_key(&MapKey::Str(kk.clone()))
                && !acc.contains(kk)
                && kwargs.scope_of(kk) == KeyScope::Exact
            {
                replacements.insert(MapKey::Str(kk.clone()), kv.clone());
            }
        }
        if !replacements.is_empty() {
            let sc = out.scope_of("**");
            out.set(
                "**",
                Value::Map(shallow_merge_maps(&rider, &replacements)),
                sc,
            );
        }
    };

    let Some(sk) = self_key.filter(|k| parent_context.entries.contains_key(*k)) else {
        for (k, v) in &parent_context.entries {
            emit_parent(&mut out, k, v);
        }
        for (k, v) in &kwargs.entries {
            if !parent_wins(k, v) {
                emit_merged(&mut out, k, v);
            }
        }
        shield_glob_rider(&mut out);
        return out;
    };

    let mut seen_self = false;
    let mut rider_after_self = false;
    for (k, v) in &parent_context.entries {
        if k == sk {
            seen_self = true;
            for (kk, kv) in &kwargs.entries {
                if !parent_wins(kk, kv) {
                    emit_merged(&mut out, kk, kv);
                }
            }
        } else if let Some(kv) = kwargs.entries.get(k) {
            if k != "**" && !parent_wins(k, kv) {
                if seen_self {
                    // BC12: parent entry written AFTER the wrapper beats the wrapper's shield!
                    out.pop(k);
                    emit_parent(&mut out, k, v);
                }
                // Else: before `self_key`, wrapper's value at `self_key` wins.
            } else {
                if k == "**" && seen_self {
                    rider_after_self = true;
                }
                emit_parent(&mut out, k, v);
            }
        } else {
            if k == "**" && seen_self {
                rider_after_self = true;
            }
            emit_parent(&mut out, k, v);
        }
    }
    if !rider_after_self {
        shield_glob_rider(&mut out);
    }
    out
}

fn merge_routing(out: &mut View, key: &str, block: &ValueMap) {
    let next_map = match out.entries.get(key) {
        Some(Value::Map(prev)) if key == "**" || out.scope_of(key) == KeyScope::Strict => {
            shallow_merge_maps(prev, block)
        }
        _ => block.clone(),
    };
    let sc = if key == "**" {
        KeyScope::Bare
    } else {
        KeyScope::Strict
    };
    out.set(key.to_string(), Value::Map(next_map), sc);
}

struct MergeSink<'a> {
    cls_name: String,
    entry: Option<RegistryEntry>,
    self_loc: Option<YamlLoc>,
    merged: View,
    has_report: bool,
    origins: IndexMap<String, String>,
    contest: IndexMap<String, Vec<(String, String, usize)>>,
    beaten_per_slot: BTreeMap<String, BTreeSet<String>>,
    _marker: Option<&'a SharedTarget>,
}

impl<'a> MergeSink<'a> {
    fn new(receiver: &Receiver, self_obj: Option<&'a SharedTarget>) -> Self {
        let self_loc =
            self_obj.and_then(|m| m.read().unwrap_or_else(|e| e.into_inner()).yaml_loc.clone());
        Self {
            cls_name: receiver.cls_name.clone(),
            entry: receiver.entry.clone(),
            self_loc,
            merged: View::new(),
            has_report: current_report().is_some(),
            origins: IndexMap::new(),
            contest: IndexMap::new(),
            beaten_per_slot: BTreeMap::new(),
            _marker: self_obj,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        key: &str,
        value: Value,
        origin: &str,
        scope: KeyScope,
        own: bool,
        gated: bool,
        pos: usize,
    ) {
        let val_repr = if self.has_report {
            value.short_display()
        } else {
            String::new()
        };
        self.merged.set(key.to_string(), value, scope);
        if self.has_report {
            self.contest.entry(key.to_string()).or_default().push((
                origin.to_string(),
                val_repr,
                pos,
            ));
        }
        if own {
            self.origins.shift_remove(key);
            return;
        }
        if trace_enabled() {
            let logger = get_logger("confluid.broadcast");
            loggair::trace!(
                logger,
                "broadcast: {:?} -> {} ({})",
                key,
                self.cls_name,
                origin
            );
        }
        if !self.has_report {
            return;
        }
        self.origins.insert(key.to_string(), origin.to_string());
        if gated {
            if let Some(rep) = current_report() {
                rep.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_used(&mark_used_key(key, origin));
            }
        }
    }

    fn dict_at_slot(
        &mut self,
        key: &str,
        block: &ValueMap,
        origin: &str,
        bare_before: BTreeSet<String>,
        keys_before: BTreeSet<String>,
    ) {
        if trace_enabled() {
            let logger = get_logger("confluid.broadcast");
            loggair::trace!(
                logger,
                "broadcast: {:?} -> {} ({}, slot value)",
                key,
                self.cls_name,
                origin
            );
        }
        if let Some(Value::Target(prev_target)) = self.merged.entries.get(key).cloned() {
            let tuned = tune_marker(&prev_target, block);
            stamp_block_positions(&tuned, block, &keys_before);
            self.merged
                .set(key.to_string(), Value::Target(tuned), KeyScope::Exact);
        } else {
            self.merged
                .set(key.to_string(), Value::Map(block.clone()), KeyScope::Exact);
            self.beaten_per_slot.insert(key.to_string(), bare_before);
        }
        if self.has_report {
            self.origins.insert(key.to_string(), origin.to_string());
        }
    }

    fn route(&mut self, key: &str, block: &ValueMap) {
        merge_routing(&mut self.merged, key, block);
    }

    fn unknown(&mut self, key: &str) -> Result<(), ConfluidError> {
        refuse_if_undeclared(self.entry.as_ref(), key, self.self_loc.as_ref())?;
        let loc_str = self
            .self_loc
            .as_ref()
            .map(|l| format!(" (receiver at {})", l.format_short()))
            .unwrap_or_default();
        let logger = get_logger("confluid.broadcast");
        loggair::warning!(
            logger,
            "{} block has no attribute {:?}{} — ignored",
            self.cls_name,
            key,
            loc_str
        );
        if let Some(rep) = current_report() {
            rep.lock().unwrap_or_else(|e| e.into_inner()).record_failed(
                key,
                &self.cls_name,
                "unknown-attribute",
                None,
            );
        }
        Ok(())
    }

    fn matched(&self, name: &str) {
        if let Some(rep) = current_report() {
            rep.lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_used(name);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn consume_block(
    block: &ValueMap,
    origin: &str,
    delivery: Delivery,
    via: &str,
    current_pos: usize,
    view: &View,
    receiver: &Receiver,
    dotted_stamp: &BTreeMap<String, BTreeSet<String>>,
    sink: &mut MergeSink<'_>,
) -> Result<(), ConfluidError> {
    let gated = delivery != Delivery::Addressed;
    let floating = delivery == Delivery::Rider;
    let expanded = expand_block_keys(block)?;

    let dotted_protected = |kwarg: &str, via_key: &str| -> bool {
        dotted_stamp
            .get(kwarg)
            .is_some_and(|beats| beats.contains(via_key))
    };

    for (raw_bk, bv) in &expanded {
        let bk = raw_bk.to_key_string();
        if bk == "**" {
            if let Value::Map(sub) = bv {
                consume_block(
                    sub,
                    ORIGIN_RIDER,
                    Delivery::Rider,
                    "**",
                    current_pos,
                    view,
                    receiver,
                    dotted_stamp,
                    sink,
                )?;
                sink.route("**", sub);
                continue;
            }
        }
        if bk == "*" {
            if let Value::Map(sub) = bv {
                sink.route("*", sub);
                continue;
            }
        }
        if let Value::Map(sub) = bv {
            if receiver.inner_names.contains(&bk)
                && matches!(delivery, Delivery::Rider | Delivery::Addressed)
            {
                consume_block(
                    sub,
                    &format!("block {bk:?}"),
                    Delivery::Addressed,
                    via,
                    current_pos,
                    view,
                    receiver,
                    dotted_stamp,
                    sink,
                )?;
                continue;
            }
            if !receiver.accepts_value(&bk, bv) {
                if receiver.dict_slot(&bk, delivery) {
                    let positions = cascade_scalar_positions(view);
                    let bare_before: BTreeSet<String> = positions
                        .into_iter()
                        .filter_map(|(k, i)| if i < current_pos { Some(k) } else { None })
                        .collect();
                    let keys_before: BTreeSet<String> =
                        view.entries.keys().take(current_pos).cloned().collect();
                    sink.dict_at_slot(&bk, sub, origin, bare_before, keys_before);
                    continue;
                }
                if !floating {
                    sink.route(&bk, sub);
                }
                continue;
            }
        }

        if gated {
            if receiver
                .blocked
                .as_ref()
                .is_some_and(|blk| !blk.contains(&bk))
                && receiver.accepts_value(&bk, bv)
                && !dotted_protected(&bk, via)
            {
                sink.apply(
                    &bk,
                    bv.clone(),
                    origin,
                    KeyScope::Exact,
                    false,
                    true,
                    current_pos,
                );
            }
            continue;
        }

        if receiver.accepts_value(&bk, bv) {
            if !dotted_protected(&bk, via) {
                sink.apply(
                    &bk,
                    bv.clone(),
                    origin,
                    KeyScope::Exact,
                    false,
                    false,
                    current_pos,
                );
            }
        } else if let Value::Target(t) = bv {
            let tgt_s = t.read().unwrap_or_else(|e| e.into_inner()).target.clone();
            if same_resolved_target(&tgt_s, receiver.entry.as_ref()) {
                if trace_enabled() {
                    let logger = get_logger("confluid.broadcast");
                    loggair::trace!(
                        logger,
                        "{}: same-target marker at {:?} skipped for {} (the self-materialization guard)",
                        origin,
                        bk,
                        receiver.cls_name
                    );
                }
            } else if receiver.acceptable.is_none() {
                // BC15: addressed marker on a `**kwargs` target is a constructor argument.
                sink.apply(
                    &bk,
                    bv.clone(),
                    origin,
                    KeyScope::Exact,
                    false,
                    false,
                    current_pos,
                );
            } else {
                sink.unknown(&bk)?;
            }
        } else if matches!(bv, Value::Reference(_)) && receiver.acceptable.is_none() {
            sink.apply(
                &bk,
                bv.clone(),
                origin,
                KeyScope::Exact,
                false,
                false,
                current_pos,
            );
        } else if matches!(bv, Value::Seq(_))
            && receiver
                .acceptable
                .as_ref()
                .map_or(true, |acc| acc.contains(&bk))
        {
            // BC16: addressed list at a declared key is a value regardless of container_kind.
            sink.apply(
                &bk,
                bv.clone(),
                origin,
                KeyScope::Exact,
                false,
                false,
                current_pos,
            );
        } else {
            sink.unknown(&bk)?;
        }
    }
    Ok(())
}

fn consume_own(
    own_kwargs: &IndexMap<String, Value>,
    current_pos: usize,
    view: &View,
    receiver: &Receiver,
    dotted_stamp: &BTreeMap<String, BTreeSet<String>>,
    sink: &mut MergeSink<'_>,
) -> Result<(), ConfluidError> {
    let vm = string_map_to_value_map(own_kwargs);
    let expanded = expand_block_keys(&vm)?;
    for (raw_k, v) in &expanded {
        let k = raw_k.to_key_string();
        if k == "**" {
            if let Value::Map(sub) = v {
                consume_block(
                    sub,
                    ORIGIN_RIDER,
                    Delivery::Rider,
                    "**",
                    current_pos,
                    view,
                    receiver,
                    dotted_stamp,
                    sink,
                )?;
                sink.route("**", sub);
                continue;
            }
        }
        if k == "*" {
            if let Value::Map(sub) = v {
                sink.route("*", sub);
                continue;
            }
        }
        if let Value::Map(sub) = v {
            if receiver.own_dict_routes(&k) {
                sink.route(&k, sub);
                continue;
            }
        }
        sink.apply(
            &k,
            v.clone(),
            "own",
            KeyScope::Exact,
            true,
            false,
            current_pos,
        );
    }
    Ok(())
}

/// Flat-view, document-order, last-write-wins kwarg assembly for a `TargetMarker`.
pub fn prepare_kwargs(
    cls_name: &str,
    own_kwargs: &IndexMap<String, Value>,
    parent_context: &View,
    self_obj: Option<&SharedTarget>,
    self_key: Option<&str>,
) -> Result<View, ConfluidError> {
    let receiver = Receiver::for_target(cls_name, own_kwargs);
    let mut sink = MergeSink::new(&receiver, self_obj);
    let dotted_stamp = self_obj
        .map(|m| {
            let g = m.read().unwrap_or_else(|e| e.into_inner());
            dotted_positions_of(&g).clone()
        })
        .unwrap_or_default();

    let dotted_protected = |kwarg: &str, via_key: &str| -> bool {
        dotted_stamp
            .get(kwarg)
            .is_some_and(|beats| beats.contains(via_key))
    };

    let mut self_unrolled = false;
    for (pos, (k, v)) in parent_context.entries.iter().enumerate() {
        if let Some(me) = self_obj {
            if !self_unrolled {
                let is_me = match v {
                    Value::Target(t) => Arc::ptr_eq(t, me),
                    _ => false,
                };
                let at_slot = if let Some(sk) = self_key {
                    k == sk
                } else {
                    is_me || holds_marker(v, me)
                };
                if at_slot {
                    consume_own(
                        own_kwargs,
                        pos,
                        parent_context,
                        &receiver,
                        &dotted_stamp,
                        &mut sink,
                    )?;
                    self_unrolled = true;
                    if is_me || holds_marker(v, me) {
                        continue;
                    }
                }
            }
        }

        if receiver.skip_bare_value(v) {
            continue;
        }
        let scope = parent_context.scope_of(k);
        if scope == KeyScope::Exact {
            continue;
        }
        if scope == KeyScope::Addressed {
            let mut single = ValueMap::new();
            single.insert(MapKey::Str(k.clone()), v.clone());
            consume_block(
                &single,
                "addressed",
                Delivery::Addressed,
                "",
                pos,
                parent_context,
                &receiver,
                &dotted_stamp,
                &mut sink,
            )?;
            continue;
        }
        if k == "**" {
            if let Value::Map(sub) = v {
                consume_block(
                    sub,
                    ORIGIN_RIDER,
                    Delivery::Rider,
                    "**",
                    pos,
                    parent_context,
                    &receiver,
                    &dotted_stamp,
                    &mut sink,
                )?;
                continue;
            }
        }
        if k == "*" {
            if let Value::Map(sub) = v {
                consume_block(
                    sub,
                    ORIGIN_GLOB_ONE,
                    Delivery::GlobOne,
                    "*",
                    pos,
                    parent_context,
                    &receiver,
                    &dotted_stamp,
                    &mut sink,
                )?;
                continue;
            }
        }
        if let Value::Map(sub) = v {
            if receiver.block_names.contains(k)
                || receiver.instance_name.as_deref() == Some(k.as_str())
            {
                sink.matched(k);
                consume_block(
                    sub,
                    &format!("block {k:?}"),
                    Delivery::Addressed,
                    k,
                    pos,
                    parent_context,
                    &receiver,
                    &dotted_stamp,
                    &mut sink,
                )?;
                continue;
            }
        }
        if scope == KeyScope::Strict {
            continue;
        }
        // BC13: bare mapping at a slot holding a marker (unless key IS that marker's instance name) is refused!
        if matches!(v, Value::Map(_)) {
            if let Some(slot_val) = own_kwargs.get(k) {
                let holds_non_matching_marker = match slot_val {
                    Value::Target(child_m) => {
                        instance_name_of_marker(child_m).as_deref() != Some(k.as_str())
                    }
                    Value::Reference(_) => true,
                    _ => false,
                };
                if holds_non_matching_marker {
                    let owner = self_key
                        .map(|sk| format!("{sk}."))
                        .unwrap_or_else(|| "<owner>.".to_string());
                    let loc = self_obj
                        .and_then(|m| m.read().unwrap_or_else(|e| e.into_inner()).yaml_loc.clone());
                    return Err(ConfluidError::config(
                        format!(
                            "{k}: {{...}} is ambiguous — the slot `{k}` of {} holds a marker. To set an attribute on that node write `{owner}{k}.<attr>: <value>`; to replace the slot write a marker (`{owner}{k}: !class:...`).",
                            receiver.cls_name
                        ),
                        loc.as_ref(),
                    ));
                }
            }
        }

        // Plain bare broadcast.
        if receiver
            .blocked
            .as_ref()
            .is_some_and(|blk| !blk.contains(k))
            && receiver.accepts_value(k, v)
            && !dotted_protected(k, k)
        {
            sink.apply(k, v.clone(), "bare", KeyScope::Bare, false, true, pos);
        }
    }

    if !self_unrolled {
        let end_pos = parent_context.entries.len();
        consume_own(
            own_kwargs,
            end_pos,
            parent_context,
            &receiver,
            &dotted_stamp,
            &mut sink,
        )?;
    }

    if sink.has_report && !sink.origins.is_empty() {
        if let Some(rep) = current_report() {
            let mut guard = rep.lock().unwrap_or_else(|e| e.into_inner());
            let label = match &receiver.instance_name {
                Some(inst) => format!("{} {inst:?}", receiver.cls_name),
                None => receiver.cls_name.clone(),
            };
            for (k, origin) in &sink.origins {
                let val_repr = sink
                    .merged
                    .entries
                    .get(k)
                    .map(Value::short_display)
                    .unwrap_or_default();
                let candidates = sink.contest.get(k).map_or(&[][..], Vec::as_slice);
                guard.record_applied(k, &label, origin, &val_repr, None, candidates);
            }
        }
    }

    sink.merged.beaten_per_slot = sink.beaten_per_slot;
    Ok(sink.merged)
}

/// Flatten a `View`'s `**` rider scalars into a deferred-marker broadcast pool.
pub fn broadcast_pool(ctx: &View) -> View {
    if !ctx.entries.contains_key("**") && !ctx.entries.contains_key("*") {
        return ctx.copy_view();
    }
    let mut pool = View::new();
    for (k, v) in &ctx.entries {
        if k == "**" {
            if let Value::Map(m) = v {
                for (gk, gv) in m {
                    if !matches!(gv, Value::Map(_)) {
                        pool.set(gk.to_key_string(), gv.clone(), KeyScope::Bare);
                    }
                }
                continue;
            }
        }
        if k == "*" && matches!(v, Value::Map(_)) {
            continue;
        }
        pool.set(k.clone(), v.clone(), ctx.scope_of(k));
    }
    pool
}

/// Callback invoked per broadcast key applied by [`merge_bare_pool_into_kwargs`].
pub type OnAppliedFn<'a> = dyn FnMut(&str, &Value) + 'a;

/// Merge a bare-key pool into a deferred marker's kwargs in place (the ONE cascade gate).
pub fn merge_bare_pool_into_kwargs(
    marker_kwargs: &mut IndexMap<String, Value>,
    pool: &View,
    target_spec: &str,
    protected: &BTreeSet<String>,
    origin: &str,
    mut on_applied: Option<&mut OnAppliedFn<'_>>,
) {
    let entry = resolve_entry_non_strict(target_spec);
    let Some(blocked) = broadcast_blocked_for_entry(entry.as_ref()) else {
        return; // `broadcast = false`
    };
    let acceptable = acceptable_keys_for_entry(entry.as_ref());
    let label = entry
        .as_ref()
        .map_or_else(|| target_spec.to_string(), |e| e.name.clone());

    for (bk, bv) in &pool.entries {
        if matches!(bv, Value::Map(_) | Value::Seq(_)) {
            continue;
        }
        if pool.scope_of(bk) != KeyScope::Bare {
            continue;
        }
        if protected.contains(bk) || blocked.contains(bk) {
            continue;
        }
        if let Value::Target(t) = bv {
            let Some(ref acc) = acceptable else {
                continue;
            };
            if !acc.contains(bk) {
                continue;
            }
            let tgt_s = t.read().unwrap_or_else(|e| e.into_inner()).target.clone();
            if same_resolved_target(&tgt_s, entry.as_ref()) {
                continue;
            }
        } else if matches!(bv, Value::Reference(_)) {
            let Some(ref acc) = acceptable else {
                continue;
            };
            if !acc.contains(bk) {
                continue;
            }
        } else if let Some(ref acc) = acceptable {
            if !acc.contains(bk) {
                continue;
            }
        }

        if trace_enabled() {
            let logger = get_logger("confluid.broadcast");
            loggair::trace!(logger, "broadcast: {:?} -> {} ({})", bk, label, origin);
        }
        marker_kwargs.insert(bk.clone(), bv.clone());
        if let Some(ref mut cb) = on_applied {
            cb(bk, bv);
        }
    }
}

/// Remove `*` / `**` glob blocks from `merged` (hand-built marker direct `flow()`) and return scalar pool.
pub fn pop_glob_routing(merged: &mut IndexMap<String, Value>, target_spec: &str) -> View {
    let mut pool = View::new();
    if let Some(Value::Map(star)) = merged.shift_remove("*") {
        for (k, v) in star {
            if !matches!(v, Value::Map(_)) {
                pool.set(k.to_key_string(), v, KeyScope::Bare);
            }
        }
    }
    if let Some(Value::Map(star2)) = merged.shift_remove("**") {
        let mut rider_view = View::new();
        for (k, v) in star2 {
            if !matches!(v, Value::Map(_)) {
                pool.set(k.to_key_string(), v.clone(), KeyScope::Bare);
                rider_view.set(k.to_key_string(), v, KeyScope::Bare);
            }
        }
        let protected: BTreeSet<String> = merged.keys().cloned().collect();
        let entry = resolve_entry_non_strict(target_spec);
        let label = entry
            .as_ref()
            .map_or_else(|| target_spec.to_string(), |e| e.name.clone());
        let rep_arc = current_report();
        let mut cb = |k: &str, v: &Value| {
            if let Some(ref rep) = rep_arc {
                let mut g = rep.lock().unwrap_or_else(|e| e.into_inner());
                g.record_applied(k, &label, ORIGIN_RIDER, &v.short_display(), None, &[]);
                g.mark_used(&mark_used_key(k, ORIGIN_RIDER));
            }
        };
        merge_bare_pool_into_kwargs(
            merged,
            &rider_view,
            target_spec,
            &protected,
            ORIGIN_RIDER,
            if rep_arc.is_some() {
                Some(&mut cb)
            } else {
                None
            },
        );
    }
    pool
}
