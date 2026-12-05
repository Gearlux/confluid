//! Plain-YAML serializer (`dump`, `dump_with`, `dump_key`), in-memory object->marker graph
//! projector (`to_markers`, `dumpable_kwargs`), `register_dump_spelling`, and BC4 dotted-line
//! re-emission (`reemit_dotted_positions`).

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};

use indexmap::IndexMap;

use crate::fluid::{
    dotted_positions_of, LiveOrigin, MapKey, SharedObject, SharedTarget, TargetMarker, Value,
    ValueMap,
};
use crate::keys::{PARTIAL_KEY, REF_KEY, TARGET_KEY};
use crate::registry::global_registry;
use crate::traits::ConfluidValue;

type DumpSpellingFn = dyn Fn(&dyn Any) -> Option<Value> + Send + Sync + 'static;

fn dump_spellings_table() -> &'static RwLock<HashMap<TypeId, Arc<DumpSpellingFn>>> {
    static TABLE: OnceLock<RwLock<HashMap<TypeId, Arc<DumpSpellingFn>>>> = OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Register a custom dump-side document spelling for concrete type `T` (§23).
///
/// Returning `None` declines custom spelling and falls back to generic slot reconstruction.
/// `to_markers()` and `configure()` are deliberately unaffected (live values keep identity).
pub fn register_dump_spelling<T: 'static, F>(spell: F)
where
    F: Fn(&T) -> Option<Value> + Send + Sync + 'static,
{
    let mut g = dump_spellings_table()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    g.insert(
        TypeId::of::<T>(),
        Arc::new(move |any_ref| any_ref.downcast_ref::<T>().and_then(&spell)),
    );
}

/// Clear registered dump spellings (for test isolation).
pub fn clear_dump_spellings() {
    dump_spellings_table()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Reconstruct dumpable kwargs of a live `SharedObject` without invoking any `#[output]` method.
pub fn dumpable_kwargs(obj: &SharedObject) -> IndexMap<String, Value> {
    let entry_opt = global_registry()
        .get_entry(&obj.registry_key, None, None)
        .ok()
        .flatten();
    let captured = obj
        .captured_kwargs
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let extra = obj
        .extra_attrs
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let inst = obj.instance.read().unwrap_or_else(|e| e.into_inner());

    let mut defaults_is_null: HashMap<&str, bool> = HashMap::new();
    let mut slot_names: Vec<&str> = Vec::new();
    if let Some(ref e) = entry_opt {
        for s in &e.slots {
            slot_names.push(s.name);
            let def_null = s
                .default_value
                .is_some_and(|dfn| matches!(dfn(), Value::Null));
            defaults_is_null.insert(s.name, def_null);
        }
    } else {
        for name in inst.slot_names() {
            slot_names.push(name);
        }
    }

    let skip_none = |param: &str, v: &Value| -> bool {
        matches!(v, Value::Null) && defaults_is_null.get(param).copied().unwrap_or(false)
    };

    let mut kwargs = IndexMap::new();
    for p in &slot_names {
        if let Some(val) = inst.get_slot_value(p) {
            if !skip_none(p, &val) {
                kwargs.insert((*p).to_string(), val);
            }
        } else if let Some(cap_val) = captured.get(*p) {
            if !skip_none(p, cap_val) {
                kwargs.insert((*p).to_string(), cap_val.clone());
            }
        }
    }

    // `#[confluid(extra_kwargs)]` constructor extras.
    if let Some(extra_kw) = inst.extra_kwargs_map() {
        for (k, v) in extra_kw {
            if !kwargs.contains_key(&k) && !skip_none(&k, &v) {
                kwargs.insert(k, v);
            }
        }
    } else if entry_opt
        .as_ref()
        .is_some_and(|e| e.marks.accepts_var_kwargs)
    {
        for (k, v) in &captured {
            if !kwargs.contains_key(k) && !slot_names.contains(&k.as_str()) && !skip_none(k, v) {
                kwargs.insert(k.clone(), v.clone());
            }
        }
    }

    // Post-init extra attributes (`__confluid_extra__`).
    for (k, v) in extra {
        if !kwargs.contains_key(&k) && !matches!(v, Value::Null) {
            kwargs.insert(k, v);
        }
    }
    kwargs
}

/// Convert a single `SharedObject` into a `SharedTarget` marker (`partial` chooses mode).
pub fn object_to_marker(obj: &SharedObject, partial: bool) -> SharedTarget {
    let mut memo = HashMap::new();
    match to_markers_with_memo(&Value::Object(obj.clone()), &mut memo) {
        Value::Target(m) => {
            m.write().unwrap_or_else(|e| e.into_inner()).partial = partial;
            m
        }
        _ => {
            let mut m = TargetMarker::new_target(&obj.registry_key);
            m.partial = partial;
            Arc::new(RwLock::new(m))
        }
    }
}

/// Convert a live object or `Value` graph into an in-memory `TargetMarker` document (`configure()` step 1).
///
/// Preserves shared object/marker pointer identity via `memo` and attaches `LiveOrigin` so
/// `configure()` maps settled markers back onto their live instances.
pub fn to_markers(value: &Value) -> Value {
    let mut memo = HashMap::new();
    to_markers_with_memo(value, &mut memo)
}

/// Memoized [`to_markers`] allowing multiple named/positional objects in one `configure()` call to
/// share a single `TargetMarker` per shared `SharedObject`.
pub fn to_markers_with_memo(value: &Value, memo: &mut HashMap<usize, SharedTarget>) -> Value {
    match value {
        Value::Target(marker) => {
            let ptr = Arc::as_ptr(marker) as usize;
            if let Some(hit) = memo.get(&ptr) {
                return Value::Target(hit.clone());
            }
            let (target, partial, raw_kw, loc, dotted) = {
                let g = marker.read().unwrap_or_else(|e| e.into_inner());
                (
                    g.target.clone(),
                    g.partial,
                    g.kwargs.clone(),
                    g.yaml_loc.clone(),
                    g.dotted_out_positioned.clone(),
                )
            };
            let mut m = TargetMarker::new_target(target);
            m.partial = partial;
            m.yaml_loc = loc;
            m.dotted_out_positioned = dotted;
            m.live_origin = Some(LiveOrigin::Marker(marker.clone()));
            let arc = Arc::new(RwLock::new(m));
            memo.insert(ptr, arc.clone());
            let mut conv_kw = IndexMap::with_capacity(raw_kw.len());
            for (k, v) in &raw_kw {
                conv_kw.insert(k.clone(), to_markers_with_memo(v, memo));
            }
            arc.write().unwrap_or_else(|e| e.into_inner()).kwargs = conv_kw;
            Value::Target(arc)
        }
        Value::Object(obj) => {
            let ptr = obj.raw_ptr;
            if let Some(hit) = memo.get(&ptr) {
                return Value::Target(hit.clone());
            }
            let pub_key = global_registry()
                .public_key_for_type_id(obj.type_id)
                .unwrap_or_else(|| obj.registry_key.clone());
            let mut m = TargetMarker::new_target(pub_key);
            m.live_origin = Some(LiveOrigin::Object(obj.clone()));
            let arc = Arc::new(RwLock::new(m));
            memo.insert(ptr, arc.clone());

            let raw_kw = dumpable_kwargs(obj);
            let mut conv_kw = IndexMap::with_capacity(raw_kw.len());
            for (k, v) in &raw_kw {
                conv_kw.insert(k.clone(), to_markers_with_memo(v, memo));
            }
            arc.write().unwrap_or_else(|e| e.into_inner()).kwargs = conv_kw;
            Value::Target(arc)
        }
        Value::Map(map) => {
            let mut out = ValueMap::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), to_markers_with_memo(v, memo));
            }
            Value::Map(out)
        }
        Value::Seq(items) => Value::Seq(
            items
                .iter()
                .map(|i| to_markers_with_memo(i, memo))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Options controlling [`dump_with`].
#[derive(Debug, Clone, Default)]
pub struct DumpOptions {
    /// Emit canonical module-qualified target keys (`module.Name`) instead of public short names.
    pub qualified: bool,
    /// Append unstated spellable defaults on unbuilt `TargetMarker`s (§36).
    pub defaults: bool,
    /// Optional custom YAML anchor names keyed by shared node identity (`usize`).
    pub anchor_names: Option<HashMap<usize, String>>,
}

impl DumpOptions {
    /// Enable `qualified = true`.
    pub fn qualified(mut self, q: bool) -> Self {
        self.qualified = q;
        self
    }

    /// Enable `defaults = true`.
    pub fn defaults(mut self, d: bool) -> Self {
        self.defaults = d;
        self
    }

    /// Provide custom YAML anchor names.
    pub fn anchor_names(mut self, names: HashMap<usize, String>) -> Self {
        self.anchor_names = Some(names);
        self
    }
}

fn is_spellable_default(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Str(_) => true,
        Value::Seq(items) => items.iter().all(is_spellable_default),
        Value::Map(m) => m
            .iter()
            .all(|(k, val)| k.as_str().is_some() && is_spellable_default(val)),
        _ => false,
    }
}

fn unstated_defaults(target_spec: &str, stated: &ValueMap) -> IndexMap<String, Value> {
    let mut out = IndexMap::new();
    let Some(entry) = global_registry()
        .get_entry(target_spec, None, None)
        .ok()
        .flatten()
    else {
        return out;
    };
    for s in &entry.slots {
        if !stated.contains_key(&MapKey::Str(s.name.to_string())) {
            if let Some(dfn) = s.default_value {
                let val = dfn();
                if is_spellable_default(&val) {
                    out.insert(s.name.to_string(), val);
                }
            }
        }
    }
    out
}

fn target_dump_spelling(target_spec: &str, qualified: bool) -> String {
    if let Some(entry) = global_registry()
        .get_entry(target_spec, None, None)
        .ok()
        .flatten()
    {
        if qualified {
            return entry.key;
        }
        return global_registry()
            .list_classes(&crate::registry::RegistryFilter::default())
            .into_iter()
            .find(|pk| pk == &entry.name || pk == &entry.key)
            .unwrap_or(entry.name);
    }
    target_spec.to_string()
}

/// Re-emit BC4 `dotted_out_positioned` kwargs as top-level dotted lines right after the last
/// sibling key they out-positioned (`load(emit(x)) == load(x)` and `emit(emit(x)) == emit(x)`).
pub fn reemit_dotted_positions(document: &ValueMap) -> ValueMap {
    let mut inserts: Vec<(isize, String, Value)> = Vec::new();
    let mut root_index: HashMap<String, isize> = HashMap::new();
    for (i, k) in document.keys().enumerate() {
        if let Some(s) = k.as_str() {
            root_index.insert(s.to_string(), i as isize);
        }
    }

    fn walk(
        node: &Value,
        path: &mut Vec<String>,
        root_index: &HashMap<String, isize>,
        seen: &mut HashSet<usize>,
        inserts: &mut Vec<(isize, String, Value)>,
    ) {
        match node {
            Value::Target(t) => {
                let ptr = Arc::as_ptr(t) as usize;
                if !seen.insert(ptr) {
                    return;
                }
                let g = t.read().unwrap_or_else(|e| e.into_inner());
                for (kwarg, beats) in dotted_positions_of(&g) {
                    if let Some(settled_val) = g.kwargs.get(kwarg) {
                        let after = beats
                            .iter()
                            .filter_map(|b| root_index.get(b).copied())
                            .max()
                            .unwrap_or(-1);
                        let mut full = path.clone();
                        full.push(kwarg.clone());
                        inserts.push((after, full.join("."), settled_val.clone()));
                    }
                }
                for (k, v) in &g.kwargs {
                    path.push(k.clone());
                    walk(v, path, root_index, seen, inserts);
                    path.pop();
                }
            }
            Value::Map(m) => {
                for (k, v) in m {
                    if let Some(ks) = k.as_str() {
                        path.push(ks.to_string());
                        walk(v, path, root_index, seen, inserts);
                        path.pop();
                    }
                }
            }
            _ => {}
        }
    }

    let mut seen = HashSet::new();
    for (k, v) in document {
        if let Some(ks) = k.as_str() {
            let mut path = vec![ks.to_string()];
            walk(v, &mut path, &root_index, &mut seen, &mut inserts);
        }
    }
    if inserts.is_empty() {
        return document.clone();
    }

    let mut out = ValueMap::new();
    for (idx, (k, v)) in document.iter().enumerate() {
        out.insert(k.clone(), v.clone());
        for (after, dotted_key, dotted_val) in &inserts {
            if *after == idx as isize {
                out.insert(MapKey::Str(dotted_key.clone()), dotted_val.clone());
            }
        }
    }
    let doc_len = document.len() as isize;
    for (after, dotted_key, dotted_val) in inserts {
        if after == -1 || after >= doc_len {
            out.entry(MapKey::Str(dotted_key)).or_insert(dotted_val);
        }
    }
    out
}

// ---- Shared Prepared Representation for `dump()` and `dump_key()` (§38) -----

#[derive(Debug, Clone)]
enum DumpNode {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq {
        id: Option<usize>,
        items: Vec<DumpNode>,
    },
    Map {
        id: Option<usize>,
        entries: Vec<(DumpScalarKey, DumpNode)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DumpScalarKey {
    Str(String),
    Int(i64),
}

fn escape_dollar(s: &str) -> String {
    if s.contains('$') {
        s.replace('$', "$$")
    } else {
        s.to_string()
    }
}

fn map_key_to_dump_key(mk: &MapKey) -> DumpScalarKey {
    match mk {
        MapKey::Str(s) => DumpScalarKey::Str(escape_dollar(s)),
        MapKey::Int(i) => DumpScalarKey::Int(*i),
    }
}

fn build_dump_node(
    val: &Value,
    opts: &DumpOptions,
    seen_counts: &mut BTreeMap<usize, usize>,
    built_by_id: &mut HashMap<usize, DumpNode>,
) -> DumpNode {
    match val {
        Value::Null => DumpNode::Null,
        Value::Bool(b) => DumpNode::Bool(*b),
        Value::Int(i) => DumpNode::Int(*i),
        Value::Float(f) => DumpNode::Float(*f),
        Value::Str(s) => DumpNode::Str(escape_dollar(s)),
        Value::Seq(items) => DumpNode::Seq {
            id: None,
            items: items
                .iter()
                .map(|item| build_dump_node(item, opts, seen_counts, built_by_id))
                .collect(),
        },
        Value::Map(m) => {
            let mut entries = Vec::with_capacity(m.len());
            for (k, v) in m {
                entries.push((
                    map_key_to_dump_key(k),
                    build_dump_node(v, opts, seen_counts, built_by_id),
                ));
            }
            DumpNode::Map { id: None, entries }
        }
        Value::Reference(r) => {
            let mut entries = Vec::with_capacity(1 + r.kwargs.len());
            entries.push((
                DumpScalarKey::Str(REF_KEY.to_string()),
                DumpNode::Str(escape_dollar(&r.path)),
            ));
            for (k, v) in &r.kwargs {
                entries.push((
                    DumpScalarKey::Str(escape_dollar(k)),
                    build_dump_node(v, opts, seen_counts, built_by_id),
                ));
            }
            DumpNode::Map { id: None, entries }
        }
        Value::Target(t) => {
            let ptr = Arc::as_ptr(t) as usize;
            let count = seen_counts.entry(ptr).or_insert(0);
            *count += 1;
            if *count > 1 {
                if let Some(existing) = built_by_id.get(&ptr) {
                    return existing.clone();
                }
            }
            let g = t.read().unwrap_or_else(|e| e.into_inner());
            let mut body = ValueMap::new();
            let spelled_t = target_dump_spelling(&g.target, opts.qualified);
            body.insert(MapKey::Str(TARGET_KEY.to_string()), Value::Str(spelled_t));
            if g.partial {
                body.insert(MapKey::Str(PARTIAL_KEY.to_string()), Value::Bool(true));
            }
            for (k, v) in &g.kwargs {
                body.insert(MapKey::Str(k.clone()), v.clone());
            }
            if opts.defaults {
                for (dk, dv) in unstated_defaults(&g.target, &body) {
                    body.insert(MapKey::Str(dk), dv);
                }
            }
            drop(g);

            let mut entries = Vec::with_capacity(body.len());
            for (k, v) in &body {
                entries.push((
                    map_key_to_dump_key(k),
                    build_dump_node(v, opts, seen_counts, built_by_id),
                ));
            }
            let node = DumpNode::Map {
                id: Some(ptr),
                entries,
            };
            built_by_id.insert(ptr, node.clone());
            node
        }
        Value::Object(obj) => {
            // Consult registered dump spellings first (§23)!
            let custom_spelled = {
                let table = dump_spellings_table()
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(spell_fn) = table.get(&obj.type_id).cloned() {
                    let inst = obj.instance.read().unwrap_or_else(|e| e.into_inner());
                    spell_fn(inst.as_any())
                } else {
                    None
                }
            };
            if let Some(custom_val) = custom_spelled {
                return build_dump_node(&custom_val, opts, seen_counts, built_by_id);
            }

            let ptr = obj.raw_ptr;
            let count = seen_counts.entry(ptr).or_insert(0);
            *count += 1;
            if *count > 1 {
                if let Some(existing) = built_by_id.get(&ptr) {
                    return existing.clone();
                }
            }

            let cls_name = if opts.qualified {
                obj.registry_key.clone()
            } else {
                global_registry()
                    .public_key_for_type_id(obj.type_id)
                    .unwrap_or_else(|| obj.short_name.clone())
            };
            let kw = dumpable_kwargs(obj);
            let mut entries = Vec::with_capacity(1 + kw.len());
            entries.push((
                DumpScalarKey::Str(TARGET_KEY.to_string()),
                DumpNode::Str(escape_dollar(&cls_name)),
            ));
            for (k, v) in &kw {
                entries.push((
                    DumpScalarKey::Str(escape_dollar(k)),
                    build_dump_node(v, opts, seen_counts, built_by_id),
                ));
            }
            let node = DumpNode::Map {
                id: Some(ptr),
                entries,
            };
            built_by_id.insert(ptr, node.clone());
            node
        }
        Value::Scope(_) => DumpNode::Null,
    }
}

fn prepare_dump_root(val: &Value, opts: &DumpOptions) -> (DumpNode, BTreeMap<usize, usize>) {
    let root_val = match val {
        Value::Map(m) => Value::Map(reemit_dotted_positions(m)),
        other => other.clone(),
    };
    let mut seen_counts = BTreeMap::new();
    let mut built_by_id = HashMap::new();
    let root_node = build_dump_node(&root_val, opts, &mut seen_counts, &mut built_by_id);
    (root_node, seen_counts)
}

/// Comparable, hashable structural key representing the exact YAML document `dump()` would write (§38).
///
/// Shared nodes reached multiple times encode as `DumpKey::Alias(ordinal)`, distinguishing a single
/// shared node in two slots from two equal independent nodes without serializing YAML text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DumpKey {
    /// Null.
    Null,
    /// Bool.
    Bool(bool),
    /// Int.
    Int(i64),
    /// Float bits.
    Float(u64),
    /// Escaped string.
    Str(String),
    /// Sequence.
    Seq(Vec<DumpKey>),
    /// Mapping.
    Map(Vec<(String, DumpKey)>),
    /// Back-reference to a previously visited shared node (`*anchor`).
    Alias(usize),
}

fn node_to_dump_key(
    node: &DumpNode,
    seen_counts: &BTreeMap<usize, usize>,
    visited: &mut HashMap<usize, usize>,
) -> DumpKey {
    match node {
        DumpNode::Null => DumpKey::Null,
        DumpNode::Bool(b) => DumpKey::Bool(*b),
        DumpNode::Int(i) => DumpKey::Int(*i),
        DumpNode::Float(f) => DumpKey::Float(f.to_bits()),
        DumpNode::Str(s) => DumpKey::Str(s.clone()),
        DumpNode::Seq { id, items } => {
            if let Some(nid) = id {
                if seen_counts.get(nid).copied().unwrap_or(0) > 1 {
                    if let Some(&ord) = visited.get(nid) {
                        return DumpKey::Alias(ord);
                    }
                    let next_ord = visited.len();
                    visited.insert(*nid, next_ord);
                }
            }
            DumpKey::Seq(
                items
                    .iter()
                    .map(|it| node_to_dump_key(it, seen_counts, visited))
                    .collect(),
            )
        }
        DumpNode::Map { id, entries } => {
            if let Some(nid) = id {
                if seen_counts.get(nid).copied().unwrap_or(0) > 1 {
                    if let Some(&ord) = visited.get(nid) {
                        return DumpKey::Alias(ord);
                    }
                    let next_ord = visited.len();
                    visited.insert(*nid, next_ord);
                }
            }
            DumpKey::Map(
                entries
                    .iter()
                    .map(|(k, v)| {
                        let ks = match k {
                            DumpScalarKey::Str(s) => format!("s:{s}"),
                            DumpScalarKey::Int(i) => format!("i:{i}"),
                        };
                        (ks, node_to_dump_key(v, seen_counts, visited))
                    })
                    .collect(),
            )
        }
    }
}

/// Compute a fast `Eq + Hash` [`DumpKey`] for any `ConfluidValue` without rendering YAML text (§38).
pub fn dump_key<T: ConfluidValue>(obj: &T, qualified: bool) -> DumpKey {
    let val = obj.to_confluid_value();
    dump_key_value(&val, qualified)
}

/// Compute a [`DumpKey`] directly from a [`Value`].
pub fn dump_key_value(val: &Value, qualified: bool) -> DumpKey {
    let opts = DumpOptions::default().qualified(qualified);
    let (root, counts) = prepare_dump_root(val, &opts);
    let mut visited = HashMap::new();
    node_to_dump_key(&root, &counts, &mut visited)
}

// ---- Deterministic Block-Style Plain YAML Writer ---------------------------

fn needs_yaml_quotes(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let trimmed = s.trim();
    if trimmed != s || s.contains('\n') || s.contains('\r') || s.contains('\t') {
        return true;
    }
    match s {
        "~" | "null" | "Null" | "NULL" | "true" | "True" | "TRUE" | "false" | "False" | "FALSE"
        | "yes" | "Yes" | "YES" | "no" | "No" | "NO" | "on" | "On" | "ON" | "off" | "Off"
        | "OFF" | ".inf" | "-.inf" | "+.inf" | ".nan" | "<<" => return true,
        _ => {}
    }
    let first = s.as_bytes()[0];
    if matches!(
        first,
        b'!' | b'&'
            | b'*'
            | b'?'
            | b'|'
            | b'>'
            | b'\''
            | b'"'
            | b'%'
            | b'@'
            | b'`'
            | b'{'
            | b'}'
            | b'['
            | b']'
            | b','
            | b'#'
            | b'-'
            | b':'
    ) {
        return true;
    }
    if s.contains(": ") || s.contains(" #") || s.ends_with(':') {
        return true;
    }
    let clean = s.replace('_', "");
    if clean.parse::<i64>().is_ok() || clean.parse::<f64>().is_ok() {
        return true;
    }
    if clean.len() > 1
        && clean.starts_with('0')
        && clean[1..].bytes().all(|b| (b'0'..=b'7').contains(&b))
    {
        return true;
    }
    false
}

fn format_yaml_string(s: &str) -> String {
    if !needs_yaml_quotes(s) {
        return s.to_string();
    }
    // Prefer single quotes when no control chars or single quotes are present (cleanest YAML).
    if !s.contains('\'') && !s.chars().any(char::is_control) {
        return format!("'{s}'");
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_yaml_float(f: f64) -> String {
    if f.is_nan() {
        return ".nan".to_string();
    }
    if f.is_infinite() {
        return if f.is_sign_positive() {
            ".inf".to_string()
        } else {
            "-.inf".to_string()
        };
    }
    let s = f.to_string();
    if s.contains('.') || s.contains('e') || s.contains('E') {
        s
    } else {
        format!("{s}.0")
    }
}

fn format_map_key(k: &DumpScalarKey) -> String {
    match k {
        DumpScalarKey::Int(i) => i.to_string(),
        DumpScalarKey::Str(s) => format_yaml_string(s),
    }
}

struct YamlEmitter<'a> {
    seen_counts: &'a BTreeMap<usize, usize>,
    custom_anchors: Option<&'a HashMap<usize, String>>,
    assigned_anchors: HashMap<usize, String>,
    emitted_anchors: HashSet<usize>,
    counter: usize,
}

impl<'a> YamlEmitter<'a> {
    fn anchor_for(&mut self, id: usize) -> Option<(String, bool)> {
        if self.seen_counts.get(&id).copied().unwrap_or(0) < 2 {
            return None;
        }
        if let Some(existing) = self.assigned_anchors.get(&id).cloned() {
            let first = self.emitted_anchors.insert(id);
            return Some((existing, first));
        }
        let name = if let Some(custom) = self.custom_anchors.and_then(|m| m.get(&id)) {
            custom.clone()
        } else {
            self.counter += 1;
            format!("id{:03}", self.counter)
        };
        self.assigned_anchors.insert(id, name.clone());
        self.emitted_anchors.insert(id);
        Some((name, true))
    }

    fn emit_node(
        &mut self,
        node: &DumpNode,
        indent: usize,
        inline_allowed: bool,
        out: &mut String,
    ) {
        let pad = " ".repeat(indent);
        match node {
            DumpNode::Null => out.push_str("null"),
            DumpNode::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            DumpNode::Int(i) => out.push_str(&i.to_string()),
            DumpNode::Float(f) => out.push_str(&format_yaml_float(*f)),
            DumpNode::Str(s) => out.push_str(&format_yaml_string(s)),
            DumpNode::Seq { id, items } => {
                let anchor_hit = id.and_then(|nid| self.anchor_for(nid));
                if let Some((anc, is_first)) = anchor_hit {
                    if !is_first {
                        out.push('*');
                        out.push_str(&anc);
                        return;
                    }
                    out.push('&');
                    out.push_str(&anc);
                    if items.is_empty() {
                        out.push_str(" []");
                        return;
                    }
                    out.push('\n');
                } else if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                for (i, item) in items.iter().enumerate() {
                    if i > 0 || !inline_allowed || id.is_some() {
                        out.push_str(&pad);
                    }
                    out.push_str("- ");
                    match item {
                        DumpNode::Map { id: mid, entries }
                            if !entries.is_empty()
                                && mid.map_or(true, |m| {
                                    self.seen_counts.get(&m).copied().unwrap_or(0) < 2
                                }) =>
                        {
                            // Compact `- key: val` first entry in sequence of mappings!
                            self.emit_map_entries(entries, indent + 2, true, out);
                        }
                        DumpNode::Seq {
                            id: sid,
                            items: sub_items,
                        } if !sub_items.is_empty()
                            && sid.map_or(true, |s| {
                                self.seen_counts.get(&s).copied().unwrap_or(0) < 2
                            }) =>
                        {
                            self.emit_node(item, indent + 2, true, out);
                        }
                        _ => {
                            self.emit_node(item, indent + 2, false, out);
                        }
                    }
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            DumpNode::Map { id, entries } => {
                let anchor_hit = id.and_then(|nid| self.anchor_for(nid));
                if let Some((anc, is_first)) = anchor_hit {
                    if !is_first {
                        out.push('*');
                        out.push_str(&anc);
                        return;
                    }
                    out.push('&');
                    out.push_str(&anc);
                    if entries.is_empty() {
                        out.push_str(" {}");
                        return;
                    }
                    out.push('\n');
                    self.emit_map_entries(entries, indent, false, out);
                    return;
                }
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                if !inline_allowed {
                    out.push('\n');
                }
                self.emit_map_entries(entries, indent, inline_allowed, out);
            }
        }
    }

    fn emit_map_entries(
        &mut self,
        entries: &[(DumpScalarKey, DumpNode)],
        indent: usize,
        first_inline: bool,
        out: &mut String,
    ) {
        let pad = " ".repeat(indent);
        for (i, (k, v)) in entries.iter().enumerate() {
            if !(i == 0 && first_inline) {
                out.push_str(&pad);
            }
            out.push_str(&format_map_key(k));
            out.push(':');
            match v {
                DumpNode::Null
                | DumpNode::Bool(_)
                | DumpNode::Int(_)
                | DumpNode::Float(_)
                | DumpNode::Str(_) => {
                    out.push(' ');
                    self.emit_node(v, indent + 2, false, out);
                    out.push('\n');
                }
                DumpNode::Seq { id, items } => {
                    let is_alias = id.is_some_and(|nid| {
                        self.seen_counts.get(&nid).copied().unwrap_or(0) >= 2
                            && self.emitted_anchors.contains(&nid)
                    });
                    if is_alias || items.is_empty() {
                        out.push(' ');
                        self.emit_node(v, indent + 2, false, out);
                        out.push('\n');
                    } else if id
                        .is_some_and(|nid| self.seen_counts.get(&nid).copied().unwrap_or(0) >= 2)
                    {
                        out.push(' ');
                        self.emit_node(v, indent + 2, false, out);
                    } else {
                        out.push('\n');
                        self.emit_node(v, indent + 2, false, out);
                    }
                }
                DumpNode::Map { id, entries: sub } => {
                    let is_alias = id.is_some_and(|nid| {
                        self.seen_counts.get(&nid).copied().unwrap_or(0) >= 2
                            && self.emitted_anchors.contains(&nid)
                    });
                    if is_alias || sub.is_empty() {
                        out.push(' ');
                        self.emit_node(v, indent + 2, false, out);
                        out.push('\n');
                    } else if id
                        .is_some_and(|nid| self.seen_counts.get(&nid).copied().unwrap_or(0) >= 2)
                    {
                        out.push(' ');
                        self.emit_node(v, indent + 2, false, out);
                    } else {
                        out.push('\n');
                        self.emit_map_entries(sub, indent + 2, false, out);
                    }
                }
            }
        }
    }
}

/// Serialize a `Value` to plain block-style YAML with [`DumpOptions`].
pub fn dump_value_with(val: &Value, opts: &DumpOptions) -> String {
    let (root, counts) = prepare_dump_root(val, opts);
    let mut emitter = YamlEmitter {
        seen_counts: &counts,
        custom_anchors: opts.anchor_names.as_ref(),
        assigned_anchors: HashMap::new(),
        emitted_anchors: HashSet::new(),
        counter: 0,
    };
    let mut out = String::new();
    match &root {
        DumpNode::Map { id, entries }
            if !entries.is_empty()
                && id.map_or(true, |nid| counts.get(&nid).copied().unwrap_or(0) < 2) =>
        {
            emitter.emit_map_entries(entries, 0, false, &mut out);
        }
        DumpNode::Seq { id: None, items } if !items.is_empty() => {
            emitter.emit_node(&root, 0, true, &mut out);
        }
        _ => {
            emitter.emit_node(&root, 0, true, &mut out);
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}

/// Serialize any `ConfluidValue` (`Shared<T>`, `SharedTrait<dyn Tr>`, struct, or `Value`) to YAML
/// with explicit [`DumpOptions`].
pub fn dump_with<T: ConfluidValue>(obj: &T, opts: &DumpOptions) -> String {
    let val = obj.to_confluid_value();
    dump_value_with(&val, opts)
}

/// Serialize any `ConfluidValue` to plain YAML with default options.
pub fn dump<T: ConfluidValue>(obj: &T) -> String {
    dump_with(obj, &DumpOptions::default())
}
