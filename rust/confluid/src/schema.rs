//! JSON Schema generation (`schema_of`, `registry_schema`, `schema_from_instance`) and
//! LLM/Gemini-safe schema sanitization (`sanitize_schema` with §39 single-emission stand-ins).

use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use serde_json::{json, Map as JsonMap, Value as JsonValue};

use crate::error::ConfluidError;
use crate::fluid::Value;
use crate::registry::global_registry;
use crate::traits::{Configurable, ConfluidValue, SchemaContext, SlotSpec};

fn value_to_json_clean(v: &Value) -> Option<JsonValue> {
    match v {
        Value::Null => Some(JsonValue::Null),
        Value::Bool(b) => Some(JsonValue::Bool(*b)),
        Value::Int(i) => Some(json!(*i)),
        Value::Float(f) => f.is_finite().then(|| json!(*f)),
        Value::Str(s) => Some(JsonValue::String(s.clone())),
        Value::Seq(items) => {
            let mut arr = Vec::with_capacity(items.len());
            for item in items {
                arr.push(value_to_json_clean(item)?);
            }
            Some(JsonValue::Array(arr))
        }
        Value::Map(m) => {
            let mut obj = JsonMap::new();
            for (k, val) in m {
                obj.insert(k.to_key_string(), value_to_json_clean(val)?);
            }
            Some(JsonValue::Object(obj))
        }
        Value::Target(t) => {
            let g = t.read().unwrap_or_else(|e| e.into_inner());
            let mut obj = JsonMap::new();
            obj.insert("_target_".into(), JsonValue::String(g.target.clone()));
            if g.partial {
                obj.insert("_partial_".into(), JsonValue::Bool(true));
            }
            for (k, kv) in &g.kwargs {
                obj.insert(k.clone(), value_to_json_clean(kv)?);
            }
            Some(JsonValue::Object(obj))
        }
        _ => None,
    }
}

pub(crate) fn slots_to_object_schema(
    title: &str,
    description: Option<&str>,
    slots: &[SlotSpec],
    accepts_var_kwargs: bool,
    ctx: &mut SchemaContext,
) -> JsonValue {
    let mut properties = JsonMap::new();
    let mut required = Vec::new();

    for s in slots {
        let mut prop = (s.schema_fn)(ctx);
        if let Some(prop_obj) = prop.as_object_mut() {
            s.constraints.apply_to_schema(prop_obj);
            if let Some(desc) = s.description {
                prop_obj.insert("description".into(), JsonValue::String(desc.to_string()));
            }
            if !s.mandatory {
                if let Some(dfn) = s.default_value {
                    if let Some(jdef) = value_to_json_clean(&dfn()) {
                        prop_obj.insert("default".into(), jdef);
                    }
                }
            }
        }
        if !s.has_default || s.mandatory {
            required.push(JsonValue::String(s.name.to_string()));
        }
        properties.insert(s.name.to_string(), prop);
    }

    let mut schema = JsonMap::new();
    schema.insert("title".into(), JsonValue::String(title.to_string()));
    if let Some(desc) = description {
        schema.insert("description".into(), JsonValue::String(desc.to_string()));
    }
    schema.insert("type".into(), JsonValue::String("object".into()));
    schema.insert("properties".into(), JsonValue::Object(properties));
    if !required.is_empty() {
        schema.insert("required".into(), JsonValue::Array(required));
    }
    schema.insert(
        "additionalProperties".into(),
        JsonValue::Bool(accepts_var_kwargs),
    );
    JsonValue::Object(schema)
}

/// Build the full root JSON Schema (including `$defs`) for a concrete `Configurable` struct `T`.
pub fn build_struct_object_schema<T: Configurable>(ctx: &mut SchemaContext) -> JsonValue {
    let marks = T::marks();
    slots_to_object_schema(
        marks.name,
        marks.description,
        &T::slots(),
        marks.accepts_var_kwargs,
        ctx,
    )
}

/// Build a `$ref` subschema registering `T` in `ctx.defs` (finite on self/mutual recursion, §29).
pub fn build_struct_ref_schema<T: Configurable>(ctx: &mut SchemaContext) -> JsonValue {
    let marks = T::marks();
    let def_name = marks.canonical_key().replace('.', "__");
    if !ctx.defs.contains_key(&def_name) && !ctx.in_flight.contains(&def_name) {
        ctx.in_flight.insert(def_name.clone());
        let body = build_struct_object_schema::<T>(ctx);
        ctx.in_flight.remove(&def_name);
        ctx.defs.insert(def_name.clone(), body);
    }
    json!({ "$ref": format!("#/$defs/{def_name}") })
}

fn attach_defs(mut root: JsonValue, ctx: SchemaContext) -> JsonValue {
    if !ctx.defs.is_empty() {
        if let Some(obj) = root.as_object_mut() {
            let mut defs_map = JsonMap::new();
            for (k, v) in ctx.defs {
                defs_map.insert(k, v);
            }
            obj.insert("$defs".into(), JsonValue::Object(defs_map));
        }
    }
    root
}

/// Generate the JSON Schema 2020-12 document for `T: Configurable`.
pub fn schema_of<T: Configurable>() -> JsonValue {
    let mut ctx = SchemaContext::default();
    let root = build_struct_object_schema::<T>(&mut ctx);
    attach_defs(root, ctx)
}

/// Generate the JSON Schema 2020-12 document for a registered target looked up by name/key.
pub fn registry_schema(spec: &str) -> Result<JsonValue, ConfluidError> {
    let Some(entry) = global_registry().resolve_class(spec, true, None, None)? else {
        unreachable!()
    };
    let mut ctx = SchemaContext::default();
    let root = slots_to_object_schema(
        &entry.name,
        entry.marks.description.as_deref(),
        &entry.slots,
        entry.marks.accepts_var_kwargs,
        &mut ctx,
    );
    Ok(attach_defs(root, ctx))
}

// ===========================================================================
// §34 Instance Schema / Path Walker (`schema_from_instance`)
// ===========================================================================

/// Walk a live `Value` / `Shared<T>` instance and collect all addressable dotted paths -> current
/// `Value` (§34: every container step uses dotted segments `items.0`, `kwargs.source`, never brackets).
pub fn instance_paths<T: ConfluidValue>(instance: &T) -> IndexMap<String, Value> {
    let root = instance.to_confluid_value();
    let mut out = IndexMap::new();
    let mut seen = HashSet::new();
    walk_instance_paths(&root, "", &mut seen, &mut out);
    out
}

fn join_seg(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else {
        format!("{prefix}.{seg}")
    }
}

fn walk_instance_paths(
    node: &Value,
    prefix: &str,
    seen: &mut HashSet<usize>,
    out: &mut IndexMap<String, Value>,
) {
    match node {
        Value::Object(obj) => {
            if !seen.insert(obj.raw_ptr) {
                return;
            }
            let kw = crate::dumper::dumpable_kwargs(obj);
            for (k, v) in &kw {
                let p = join_seg(prefix, k);
                out.insert(p.clone(), v.clone());
                walk_instance_paths(v, &p, seen, out);
            }
        }
        Value::Target(t) => {
            let ptr = std::sync::Arc::as_ptr(t) as usize;
            if !seen.insert(ptr) {
                return;
            }
            let g = t.read().unwrap_or_else(|e| e.into_inner());
            for (k, v) in &g.kwargs {
                let p = join_seg(prefix, k);
                out.insert(p.clone(), v.clone());
                walk_instance_paths(v, &p, seen, out);
            }
        }
        Value::Map(m) => {
            for (k, v) in m {
                let p = join_seg(prefix, &k.to_key_string());
                out.insert(p.clone(), v.clone());
                walk_instance_paths(v, &p, seen, out);
            }
        }
        Value::Seq(items) => {
            for (idx, item) in items.iter().enumerate() {
                let p = join_seg(prefix, &idx.to_string());
                out.insert(p.clone(), item.clone());
                walk_instance_paths(item, &p, seen, out);
            }
        }
        _ => {}
    }
}

// ===========================================================================
// §39 LLM / Gemini Schema Sanitizer (`sanitize_schema`)
// ===========================================================================

const DICT_OF_SCHEMA_KEYS: &[&str] = &["properties"];
const LIST_OF_SCHEMA_KEYS: &[&str] = &["anyOf", "oneOf", "allOf", "prefixItems"];
const SINGLE_SCHEMA_KEYS: &[&str] = &["items", "additionalProperties", "not", "contains"];

const STRIP_KEYS: &[&str] = &[
    "$schema",
    "$id",
    "$anchor",
    "$comment",
    "$ref",
    "$defs",
    "definitions",
    "$dynamicRef",
    "$dynamicAnchor",
    "additionalProperties",
    "unevaluatedProperties",
    "patternProperties",
    "propertyNames",
    "additionalItems",
    "unevaluatedItems",
    "dependentSchemas",
    "dependentRequired",
    "if",
    "then",
    "else",
    "not",
    "allOf",
    "examples",
    "$vocabulary",
];

const SAFE_FORMATS: &[&str] = &[
    "date-time",
    "date",
    "time",
    "float",
    "double",
    "int32",
    "int64",
    "enum",
];

fn ref_name(obj: &JsonMap<String, JsonValue>) -> Option<String> {
    let s = obj.get("$ref")?.as_str()?;
    Some(s.rsplit('/').next().unwrap_or(s).to_string())
}

fn subschemas_of(obj: &JsonMap<String, JsonValue>) -> Vec<&JsonValue> {
    let mut found = Vec::new();
    for (k, v) in obj {
        if k == "$defs" || k == "definitions" {
            continue;
        }
        if DICT_OF_SCHEMA_KEYS.contains(&k.as_str()) {
            if let Some(m) = v.as_object() {
                found.extend(m.values());
            }
        } else if LIST_OF_SCHEMA_KEYS.contains(&k.as_str()) {
            if let Some(arr) = v.as_array() {
                found.extend(arr.iter());
            }
        } else if SINGLE_SCHEMA_KEYS.contains(&k.as_str()) && (v.is_object() || v.is_array()) {
            found.push(v);
        }
    }
    found
}

fn find_repeated_defs(schema: &JsonValue, defs: &IndexMap<String, JsonValue>) -> BTreeSet<String> {
    let mut uses: HashMap<String, usize> = HashMap::new();
    let mut pending: Vec<&JsonValue> = vec![schema];
    while let Some(node) = pending.pop() {
        if let Some(arr) = node.as_array() {
            pending.extend(arr.iter());
            continue;
        }
        let Some(obj) = node.as_object() else {
            continue;
        };
        let effective_ref = if let Some(rn) = ref_name(obj) {
            Some(rn)
        } else {
            obj.get("allOf")
                .and_then(JsonValue::as_array)
                .filter(|a| a.len() == 1)
                .and_then(|a| a[0].as_object())
                .filter(|o| o.len() == 1)
                .and_then(ref_name)
        };
        if let Some(name) = effective_ref {
            let count = uses.entry(name.clone()).or_insert(0);
            *count += 1;
            if *count == 1 {
                if let Some(def_body) = defs.get(&name) {
                    pending.push(def_body);
                }
            }
        }
        pending.extend(subschemas_of(obj));
    }
    uses.into_iter()
        .filter_map(|(name, count)| if count > 1 { Some(name) } else { None })
        .collect()
}

fn merge_into(base: &mut JsonMap<String, JsonValue>, extra: JsonMap<String, JsonValue>) {
    for (k, v) in extra {
        if k == "properties" {
            if let (Some(JsonValue::Object(base_props)), JsonValue::Object(ext_props)) =
                (base.get_mut(&k), &v)
            {
                for (pk, pv) in ext_props {
                    base_props.insert(pk.clone(), pv.clone());
                }
                continue;
            }
        }
        if k == "required" {
            if let (Some(JsonValue::Array(base_req)), JsonValue::Array(ext_req)) =
                (base.get_mut(&k), &v)
            {
                for item in ext_req {
                    if !base_req.contains(item) {
                        base_req.push(item.clone());
                    }
                }
                continue;
            }
        }
        if !base.contains_key(&k) || matches!(k.as_str(), "description" | "default" | "title") {
            base.insert(k, v);
        }
    }
}

fn stand_in(name: &str, siblings: JsonMap<String, JsonValue>) -> JsonValue {
    let note = format!("{name}: written out in full where it first appears in this schema");
    let mut out = JsonMap::new();
    out.insert("type".into(), JsonValue::String("object".into()));
    merge_into(&mut out, siblings);
    let desc = match out.get("description").and_then(JsonValue::as_str) {
        Some(own) if !own.is_empty() => format!("{own} ({note})"),
        _ => note,
    };
    out.insert("description".into(), JsonValue::String(desc));
    out.insert("title".into(), JsonValue::String(name.to_string()));
    JsonValue::Object(out)
}

fn deref_node(
    node: &JsonValue,
    defs: &IndexMap<String, JsonValue>,
    stack: &mut Vec<String>,
    repeated: &BTreeSet<String>,
    written: &mut BTreeSet<String>,
) -> JsonValue {
    if let Some(arr) = node.as_array() {
        return JsonValue::Array(
            arr.iter()
                .map(|it| deref_node(it, defs, stack, repeated, written))
                .collect(),
        );
    }
    let Some(orig_obj) = node.as_object() else {
        return node.clone();
    };

    // Unwrap single-`$ref` `allOf` wrapper so stand-in keeps its `$defs` name (§39).
    let mut obj = orig_obj.clone();
    if !obj.contains_key("$ref") {
        let single_ref = obj
            .get("allOf")
            .and_then(JsonValue::as_array)
            .filter(|w| w.len() == 1)
            .and_then(|w| w[0].as_object())
            .filter(|o| o.len() == 1)
            .and_then(|o| o.get("$ref"))
            .cloned();
        if let Some(rval) = single_ref {
            obj.remove("allOf");
            obj.insert("$ref".into(), rval);
        }
    }

    if let Some(name) = ref_name(&obj) {
        let mut raw_siblings = obj.clone();
        raw_siblings.remove("$ref");
        let siblings = deref_children(&raw_siblings, defs, stack, repeated, written);

        if stack.iter().any(|s| s == &name) {
            let mut base = JsonMap::new();
            base.insert("type".into(), JsonValue::String("object".into()));
            base.insert(
                "description".into(),
                JsonValue::String("(recursive schema truncated for LLM compatibility)".into()),
            );
            merge_into(&mut base, siblings);
            return JsonValue::Object(base);
        }
        let Some(target) = defs.get(&name) else {
            let mut base = JsonMap::new();
            base.insert("type".into(), JsonValue::String("object".into()));
            merge_into(&mut base, siblings);
            return JsonValue::Object(base);
        };
        if written.contains(&name) {
            return stand_in(&name, siblings);
        }
        if repeated.contains(&name) {
            written.insert(name.clone());
        }
        stack.push(name.clone());
        let expanded = deref_node(target, defs, stack, repeated, written);
        stack.pop();

        let mut out = expanded.as_object().cloned().unwrap_or_else(|| {
            let mut m = JsonMap::new();
            m.insert("type".into(), JsonValue::String("object".into()));
            m
        });
        merge_into(&mut out, siblings);
        if repeated.contains(&name) {
            out.insert("title".into(), JsonValue::String(name));
        }
        return JsonValue::Object(out);
    }

    if let Some(JsonValue::Array(all_of)) = obj.get("allOf").cloned() {
        let mut merged = JsonMap::new();
        for member in &all_of {
            let part = deref_node(member, defs, stack, repeated, written);
            if let JsonValue::Object(part_obj) = part {
                merge_into(&mut merged, part_obj);
            }
        }
        let mut rest_raw = obj;
        rest_raw.remove("allOf");
        let rest = deref_children(&rest_raw, defs, stack, repeated, written);
        merge_into(&mut merged, rest);
        return JsonValue::Object(merged);
    }

    JsonValue::Object(deref_children(&obj, defs, stack, repeated, written))
}

fn deref_children(
    obj: &JsonMap<String, JsonValue>,
    defs: &IndexMap<String, JsonValue>,
    stack: &mut Vec<String>,
    repeated: &BTreeSet<String>,
    written: &mut BTreeSet<String>,
) -> JsonMap<String, JsonValue> {
    let mut out = JsonMap::new();
    for (k, v) in obj {
        if k == "$defs" || k == "definitions" {
            continue;
        }
        if DICT_OF_SCHEMA_KEYS.contains(&k.as_str()) {
            if let Some(sub_m) = v.as_object() {
                let mut nm = JsonMap::new();
                for (sk, sv) in sub_m {
                    nm.insert(sk.clone(), deref_node(sv, defs, stack, repeated, written));
                }
                out.insert(k.clone(), JsonValue::Object(nm));
                continue;
            }
        }
        if LIST_OF_SCHEMA_KEYS.contains(&k.as_str()) {
            if let Some(arr) = v.as_array() {
                let na: Vec<JsonValue> = arr
                    .iter()
                    .map(|sv| deref_node(sv, defs, stack, repeated, written))
                    .collect();
                out.insert(k.clone(), JsonValue::Array(na));
                continue;
            }
        }
        if SINGLE_SCHEMA_KEYS.contains(&k.as_str()) && (v.is_object() || v.is_array()) {
            out.insert(k.clone(), deref_node(v, defs, stack, repeated, written));
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn infer_enum_type(val: &JsonValue) -> &'static str {
    match val {
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "integer"
            } else {
                "number"
            }
        }
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
        _ => "string",
    }
}

fn normalize_node(node: &JsonValue) -> JsonValue {
    if let Some(arr) = node.as_array() {
        return JsonValue::Array(arr.iter().map(normalize_node).collect());
    }
    let Some(orig_obj) = node.as_object() else {
        return node.clone();
    };
    let mut obj = orig_obj.clone();

    if let Some(c) = obj.remove("const") {
        obj.insert("enum".into(), JsonValue::Array(vec![c]));
    }

    if let Some(JsonValue::Array(types)) = obj.get("type").cloned() {
        let has_null = types.iter().any(|t| t.as_str() == Some("null"));
        let non_null: Vec<JsonValue> = types
            .into_iter()
            .filter(|t| t.as_str() != Some("null"))
            .collect();
        if has_null {
            obj.insert("nullable".into(), JsonValue::Bool(true));
        }
        let first_t = non_null
            .into_iter()
            .next()
            .unwrap_or_else(|| JsonValue::String("object".into()));
        obj.insert("type".into(), first_t);
    }

    for key in ["anyOf", "oneOf"] {
        if let Some(JsonValue::Array(raw_members)) = obj.remove(key) {
            let members: Vec<JsonValue> = raw_members.iter().map(normalize_node).collect();
            let mut non_null = Vec::new();
            let mut has_null = false;
            for m in members {
                if m.as_object()
                    .and_then(|mo| mo.get("type"))
                    .and_then(JsonValue::as_str)
                    == Some("null")
                {
                    has_null = true;
                } else {
                    non_null.push(m);
                }
            }
            if non_null.len() == 1 {
                if let JsonValue::Object(single) = non_null.into_iter().next().expect("len == 1") {
                    for (sk, sv) in single {
                        obj.insert(sk, sv);
                    }
                }
            } else if non_null.is_empty() {
                obj.insert("type".into(), JsonValue::String("object".into()));
            } else {
                obj.insert(key.into(), JsonValue::Array(non_null));
            }
            if has_null {
                obj.insert("nullable".into(), JsonValue::Bool(true));
            }
            break;
        }
    }

    if let Some(JsonValue::Object(props)) = obj.get("properties").cloned() {
        let mut np = JsonMap::new();
        for (pk, pv) in props {
            np.insert(pk, normalize_node(&pv));
        }
        obj.insert("properties".into(), JsonValue::Object(np));
    }
    if let Some(items) = obj.get("items").cloned() {
        if items.is_object() || items.is_array() {
            obj.insert("items".into(), normalize_node(&items));
        }
    }
    if let Some(JsonValue::Array(pitems)) = obj.get("prefixItems").cloned() {
        obj.insert(
            "prefixItems".into(),
            JsonValue::Array(pitems.iter().map(normalize_node).collect()),
        );
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(JsonValue::Array(arr)) = obj.get(key).cloned() {
            obj.insert(
                key.into(),
                JsonValue::Array(arr.iter().map(normalize_node).collect()),
            );
        }
    }

    for strip in STRIP_KEYS {
        obj.remove(*strip);
    }

    let bad_format = obj
        .get("format")
        .and_then(JsonValue::as_str)
        .is_some_and(|fmt_s| !SAFE_FORMATS.contains(&fmt_s));
    if bad_format {
        obj.remove("format");
    }

    if !obj.contains_key("type") {
        if obj.contains_key("properties") {
            obj.insert("type".into(), JsonValue::String("object".into()));
        } else if obj.contains_key("items") || obj.contains_key("prefixItems") {
            obj.insert("type".into(), JsonValue::String("array".into()));
        } else if let Some(first_enum) = obj
            .get("enum")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
        {
            obj.insert(
                "type".into(),
                JsonValue::String(infer_enum_type(first_enum).into()),
            );
        }
    }

    if obj.get("type").and_then(JsonValue::as_str) == Some("array") && !obj.contains_key("items") {
        let fallback = obj
            .get("prefixItems")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or_else(|| json!({"type": "string"}));
        obj.insert("items".into(), fallback);
    }

    JsonValue::Object(obj)
}

/// Pure JSON Schema sanitizer producing an OpenAPI-3.0 / Gemini / Anthropic-compatible schema.
///
/// Implements §39: definitions referenced once are inlined; definitions referenced more than once
/// are written out in full on first appearance (`title = name`) and replaced with a descriptive
/// stand-in of that name on all subsequent appearances.
pub fn sanitize_schema(schema: &JsonValue) -> JsonValue {
    let Some(root_obj) = schema.as_object() else {
        return schema.clone();
    };
    let mut defs = IndexMap::new();
    for key in ["definitions", "$defs"] {
        if let Some(JsonValue::Object(dm)) = root_obj.get(key) {
            for (dk, dv) in dm {
                defs.insert(dk.clone(), dv.clone());
            }
        }
    }
    let repeated = find_repeated_defs(schema, &defs);
    let mut stack = Vec::new();
    let mut written = BTreeSet::new();
    let derefed = deref_node(schema, &defs, &mut stack, &repeated, &mut written);
    normalize_node(&derefed)
}
