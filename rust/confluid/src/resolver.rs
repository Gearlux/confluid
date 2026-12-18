//! Single-pass interpolation (`${VAR}`, `${VAR:default}`, `${env:VAR,fallback}`, `${a.b.c:default}`,
//! bare `$VAR`, opaque `$$`), structural path grammar, `${ref:...}` hoisting, `fold_reference_kwargs`,
//! quoted marker-string refusal, and plain `parse_value`.

use std::collections::HashSet;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};

use loggair::get_logger;
use regex::Regex;

use crate::error::{ConfluidError, YamlLoc};
use crate::fluid::{MapKey, ReferenceMarker, SharedTarget, Value, ValueMap, ValueMapExt};
use crate::keys::{NOTSCOPE_KEY, PARTIAL_KEY, REF_KEY, SCOPE_KEY, TARGET_KEY};
use crate::merger::deep_merge_kwargs;
use crate::report::ConfigurationReport;
use crate::state::current_report;

/// Exact prefixes of quoted strings refused as misplaced YAML tags.
pub const STRING_MARKERS_ALL: &[&str; 6] = &[
    "!class:",
    "!partial:",
    "!lazy:",
    "!ref:",
    "!notscope:",
    "!scope:",
];

const ENV_RESOLVERS: &[&str] = &["env", "oc.env"];
const MARKER_RESOLVERS: &[&str] = &["ref", "clone"];
/// `${here}` / `${here:../data}`: the folder of the file it is written in, and a path from it (§46).
const HERE_RESOLVER: &str = "here";

/// Parsed path segment in Confluid's structural path grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    /// Mapping string key (`a.b`).
    Key(String),
    /// Integer index (`items[0]`, `items[-1]`, or `items.0`).
    Idx(isize),
    /// Dynamic bracketed reference (`items[idx]` or `packs[config.which]`).
    IdxRef(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placeholder {
    pub start: usize,
    pub end: usize,
    pub name: String,
    pub arg: Option<String>,
}

fn is_placeholder_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'[' | b']' | b'-')
}

/// Balanced scanner for `${name}` / `${name:arg}` at byte offset `start` (§31).
///
/// Nested `${...}` inside `arg` balance their own `}`; any other brace is plain text.
pub(crate) fn scan_placeholder(value: &str, start: usize) -> Option<Placeholder> {
    let bytes = value.as_bytes();
    if start + 2 >= bytes.len() || &bytes[start..start + 2] != b"${" {
        return None;
    }
    let mut name_end = start + 2;
    while name_end < bytes.len() && is_placeholder_name_char(bytes[name_end]) {
        name_end += 1;
    }
    if name_end == start + 2 || name_end >= bytes.len() {
        return None;
    }
    let name = value[start + 2..name_end].to_string();
    if bytes[name_end] == b'}' {
        return Some(Placeholder {
            start,
            end: name_end + 1,
            name,
            arg: None,
        });
    }
    if bytes[name_end] != b':' {
        return None;
    }
    let mut depth = 0usize;
    let mut at = name_end + 1;
    while at < bytes.len() {
        if at + 1 < bytes.len() && bytes[at] == b'$' && bytes[at + 1] == b'{' {
            depth += 1;
            at += 2;
            continue;
        }
        if bytes[at] == b'}' {
            if depth == 0 {
                if at == name_end + 1 {
                    return None;
                }
                return Some(Placeholder {
                    start,
                    end: at + 1,
                    name,
                    arg: Some(value[name_end + 1..at].to_string()),
                });
            }
            depth -= 1;
        }
        at += 1;
    }
    None
}

pub(crate) fn find_placeholders(value: &str) -> Vec<Placeholder> {
    let mut found = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = value[search_from..].find("${") {
        let at = search_from + rel;
        if let Some(ph) = scan_placeholder(value, at) {
            search_from = ph.end;
            found.push(ph);
        } else {
            search_from = at + 2;
        }
    }
    found
}

pub(crate) fn whole_placeholder(value: &str) -> Option<Placeholder> {
    if !value.starts_with("${") {
        return None;
    }
    let ph = scan_placeholder(value, 0)?;
    if ph.end == value.len() {
        Some(ph)
    } else {
        None
    }
}

/// Fill in every `${here}` / `${here:<path>}` of the parsed document of `file`, before its includes are pasted (§46).
/// Keys are left alone, as interpolation leaves them.
pub(crate) fn fill_here(data: &mut Value, file: &Path) -> Result<(), ConfluidError> {
    match data {
        Value::Str(text) => {
            if text.contains("${here") {
                let parts: Result<Vec<String>, ConfluidError> =
                    text.split("$$").map(|part| here_in(part, file)).collect();
                *text = parts?.join("$$"); // `$$` is the literal-`$` escape, as in pass 6
            }
        }
        Value::Seq(items) => {
            for item in items {
                fill_here(item, file)?;
            }
        }
        Value::Map(map) => {
            for value in map.values_mut() {
                fill_here(value, file)?;
            }
        }
        Value::Target(target) => {
            let mut marker = target.write().unwrap_or_else(|e| e.into_inner());
            for value in marker.kwargs.values_mut() {
                fill_here(value, file)?;
            }
        }
        Value::Reference(reference) => {
            for value in reference.kwargs.values_mut() {
                fill_here(value, file)?;
            }
        }
        Value::Scope(block) => fill_here(&mut block.contents, file)?,
        _ => {}
    }
    Ok(())
}

fn here_in(text: &str, file: &Path) -> Result<String, ConfluidError> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for found in find_placeholders(text) {
        let written = &text[found.start..found.end];
        let filled = if found.name == HERE_RESOLVER {
            here_path(written, found.arg.as_deref(), file)?
        } else {
            match found.arg.as_deref().filter(|arg| arg.contains("${here")) {
                // a fallback: ${env:OUT,${here:out}}
                Some(arg) => format!("${{{}:{}}}", found.name, here_in(arg, file)?),
                None => continue,
            }
        };
        out.push_str(&text[last..found.start]);
        out.push_str(&filled);
        last = found.end;
    }
    out.push_str(&text[last..]);
    Ok(out)
}

/// The absolute path one `${here…}` names; a `$` of the folder's own name is escaped, since pass 6 reads this text.
fn here_path(written: &str, arg: Option<&str>, file: &Path) -> Result<String, ConfluidError> {
    let path = arg.unwrap_or("").trim();
    let nested = path.contains("${");
    if nested || Path::new(path).is_absolute() {
        let what = if nested {
            "another placeholder"
        } else {
            "an absolute path"
        };
        return Err(ConfluidError::config(
            format!(
                "{written} takes a path from the file's own folder, written out — not {what} (in {})",
                file.display()
            ),
            None,
        ));
    }
    let mut folder = file.parent().unwrap_or(file).to_path_buf();
    for part in Path::new(path).components() {
        match part {
            Component::ParentDir => {
                folder.pop();
            }
            Component::Normal(name) => folder.push(name),
            _ => {}
        }
    }
    Ok(folder.display().to_string().replace('$', "$$"))
}

/// Split inline `Target(a=1, b=2)` argument list into `(key, raw_value)` pairs.
pub fn split_inline_pairs(args_str: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    if !args_str.trim().is_empty() {
        for pair in args_str.split(',') {
            if let Some((k, v)) = pair.split_once('=') {
                pairs.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
    }
    pairs
}

fn plain_yaml_for(value: &str) -> String {
    let prefix = STRING_MARKERS_ALL
        .iter()
        .copied()
        .find(|m| value.starts_with(m))
        .unwrap_or("");
    let body = value[prefix.len()..].trim();
    if prefix == "!ref:" {
        return if body.is_empty() {
            format!("{{{REF_KEY}: <path>}}")
        } else {
            format!("{{{REF_KEY}: {body}}}")
        };
    }
    if prefix == "!scope:" || prefix == "!notscope:" {
        let key = if prefix == "!scope:" {
            SCOPE_KEY
        } else {
            NOTSCOPE_KEY
        };
        let (dim, val) = body.split_once('=').unwrap_or((body, ""));
        let dim_s = if dim.is_empty() { "<dimension>" } else { dim };
        return format!("{{{key}: {{{dim_s}: {val}}}}}");
    }
    let call_re = Regex::new(r"^([\w.@=/,~$-]+)\((.*)\)$").expect("valid target call regex");
    let (name, inline_pairs) = if let Some(caps) = call_re.captures(body) {
        (
            caps.get(1).map_or("", |m| m.as_str()),
            split_inline_pairs(caps.get(2).map_or("", |m| m.as_str())),
        )
    } else {
        (body, Vec::new())
    };
    let mut parts = vec![format!(
        "{TARGET_KEY}: {}",
        if name.is_empty() { "<Target>" } else { name }
    )];
    if prefix == "!partial:" || prefix == "!lazy:" {
        parts.push(format!("{PARTIAL_KEY}: true"));
    }
    for (k, v) in inline_pairs {
        parts.push(format!("{k}: {v}"));
    }
    format!("{{{}}}", parts.join(", "))
}

/// Refuse a marker written as a quoted string (`"!class:..."`, `"!ref:..."`, etc.).
pub fn refuse_marker_string(value: &str, where_desc: &str) -> ConfluidError {
    let tag = value.split('(').next().unwrap_or(value);
    ConfluidError::config(
        format!(
            "{value:?} is a marker written as a quoted STRING, which confluid does not parse {where_desc}. Write the tag unquoted — `{tag}` with a block body for nested values — or the reserved-key form:\n\n    {}\n",
            plain_yaml_for(value)
        ),
        None,
    )
}

/// Check if `value` starts with one of `STRING_MARKERS_ALL`.
#[inline]
pub fn starts_with_marker_prefix(value: &str) -> bool {
    STRING_MARKERS_ALL.iter().any(|p| value.starts_with(p))
}

/// Tokenize a reference / config path (`a.b[0].c[idx]`) into `PathSegment`s.
pub fn parse_path_segments(path: &str) -> Option<Vec<PathSegment>> {
    if path.is_empty() {
        return None;
    }
    let token_re = Regex::new(r"^\.?([A-Za-z0-9_][A-Za-z0-9_-]*)|^\[([^\[\]]+)\]")
        .expect("valid path token regex");
    let int_re = Regex::new(r"^-?\d+$").expect("valid int regex");

    let mut segments = Vec::new();
    let mut pos = 0usize;
    while pos < path.len() {
        let slice = &path[pos..];
        let caps = token_re.captures(slice)?;
        let full = caps.get(0)?;
        if full.end() == 0 {
            return None;
        }
        if let Some(bracket) = caps.get(2) {
            let inner = bracket.as_str().trim();
            if int_re.is_match(inner) {
                segments.push(PathSegment::Idx(inner.parse::<isize>().ok()?));
            } else {
                segments.push(PathSegment::IdxRef(inner.to_string()));
            }
        } else {
            let bare = caps.get(1)?;
            let text = bare.as_str();
            if int_re.is_match(text) {
                segments.push(PathSegment::Idx(text.parse::<isize>().ok()?));
            } else {
                segments.push(PathSegment::Key(text.to_string()));
            }
        }
        pos += full.end();
    }
    Some(segments)
}

fn index_seq(items: &[Value], idx: isize) -> Option<&Value> {
    let len = items.len() as isize;
    let resolved = if idx < 0 { len + idx } else { idx };
    if resolved >= 0 && resolved < len {
        items.get(resolved as usize)
    } else {
        None
    }
}

/// Walk `segments` structurally through nested `Value::Map` and `Value::Seq` only.
///
/// Returns `Ok(Some(Value))` when found (including `Value::Null`!), and `Ok(None)` on a structural miss.
pub fn walk_path_segments(
    segments: &[PathSegment],
    context: &Value,
) -> Result<Option<Value>, ConfluidError> {
    let mut current: &Value = context;
    for seg in segments {
        match seg {
            PathSegment::Key(k) => {
                let Some(map) = current.as_map() else {
                    return Ok(None);
                };
                let Some(nxt) = map.get_str(k) else {
                    return Ok(None);
                };
                current = nxt;
            }
            PathSegment::Idx(idx) => match current {
                Value::Seq(items) => {
                    let Some(nxt) = index_seq(items, *idx) else {
                        return Ok(None);
                    };
                    current = nxt;
                }
                Value::Map(map) => {
                    if let Some(nxt) = map.get(&MapKey::Int(*idx as i64)) {
                        current = nxt;
                    } else if let Some(nxt) = map.get_str(&idx.to_string()) {
                        current = nxt;
                    } else {
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            },
            PathSegment::IdxRef(ref_name) => {
                let Some(ref_val) = lookup_path(ref_name, context)? else {
                    return Ok(None);
                };
                match (current, ref_val) {
                    (Value::Seq(items), Value::Int(i)) => {
                        let Some(nxt) = index_seq(items, i as isize) else {
                            return Ok(None);
                        };
                        current = nxt;
                    }
                    (Value::Map(map), Value::Int(i)) => {
                        if let Some(nxt) = map.get(&MapKey::Int(i)) {
                            current = nxt;
                        } else if let Some(nxt) = map.get_str(&i.to_string()) {
                            current = nxt;
                        } else {
                            return Ok(None);
                        }
                    }
                    (Value::Map(map), Value::Str(s)) => {
                        let Some(nxt) = map.get_str(&s) else {
                            return Ok(None);
                        };
                        current = nxt;
                    }
                    _ => return Ok(None),
                }
            }
        }
    }
    Ok(Some(current.clone()))
}

/// Structural path lookup returning `Ok(Some(found))` when found (even if `Value::Null`) or `Ok(None)` on miss.
pub fn lookup_path_found(path: &str, context: &Value) -> Result<Option<Value>, ConfluidError> {
    if let Some(map) = context.as_map() {
        if let Some(exact) = map.get_str(path) {
            return Ok(Some(exact.clone()));
        }
    }
    let Some(segments) = parse_path_segments(path) else {
        return Ok(None);
    };
    walk_path_segments(&segments, context)
}

/// Legacy path lookup where a found `Value::Null` is treated as `None` (used by `$key` selectors and Pass-6 aliasing).
pub fn lookup_path(path: &str, context: &Value) -> Result<Option<Value>, ConfluidError> {
    match lookup_path_found(path, context)? {
        Some(Value::Null) | None => Ok(None),
        Some(other) => Ok(Some(other)),
    }
}

/// First segment of a reference path (`"split"` for `"split.train"` or `"packs[0].x"`).
pub fn first_segment(target: &str) -> String {
    let token_re = Regex::new(r"^\.?([A-Za-z0-9_][A-Za-z0-9_-]*)").expect("valid first seg regex");
    token_re
        .captures(target)
        .and_then(|c| c.get(1))
        .map_or_else(|| target.to_string(), |m| m.as_str().to_string())
}

/// Check if walking `name` structurally enters a `Fluid` marker (`Target` / `Reference`).
pub fn path_enters_marker(name: &str, context: &Value) -> Option<String> {
    let segments = parse_path_segments(name)?;
    let mut node = context;
    let mut walked = Vec::new();
    for seg in segments {
        if node.is_fluid() {
            return Some(walked.join("."));
        }
        match seg {
            PathSegment::Key(k) => {
                let map = node.as_map()?;
                node = map.get_str(&k)?;
                walked.push(k);
            }
            PathSegment::Idx(idx) => {
                let items = node.as_seq()?;
                node = index_seq(items, idx)?;
                walked.push(idx.to_string());
            }
            PathSegment::IdxRef(_) => return None,
        }
    }
    None
}

/// Refuse removed attribute references (`!ref:split.train`) and method-call references (`!ref:obj.build()`).
pub fn refuse_attribute_reference(
    target: &str,
    context: Option<&Value>,
    loc: Option<&YamlLoc>,
) -> Result<(), ConfluidError> {
    let call_re = Regex::new(r"^(.+)\.([\w-]+)\(\)$").expect("valid call suffix regex");
    if let Some(caps) = call_re.captures(target) {
        let base = caps.get(1).map_or("", |m| m.as_str());
        let method = caps.get(2).map_or("", |m| m.as_str());
        let first = first_segment(target);
        return Err(ConfluidError::config(
            format!(
                "!ref:{target} calls the METHOD `{method}` of the object built at `{base}` — method-call references are refused (architecture record 19). Compute the value on the consumer side, or expose it as a constructor parameter of the class that needs it and reference the whole object (`!ref:{first}`)."
            ),
            loc,
        ));
    }
    let Some(ctx) = context else {
        return Ok(());
    };
    let Some(ctx_map) = ctx.as_map() else {
        return Ok(());
    };
    let first = first_segment(target);
    if !ctx_map.contains_str(&first) || (!target.contains('.') && !target.contains('[')) {
        return Ok(());
    }
    if lookup_path_found(target, ctx)?.is_some() {
        return Ok(());
    }
    let attr = target.rsplit('.').next().unwrap_or(target);
    Err(ConfluidError::config(
        format!(
            "!ref:{target} reads the ATTRIBUTE `{attr}` of the object built at `{first}` — attribute references are refused (architecture record 19). Read the attribute on the consumer side: give `{first}`'s class a selector parameter and reference the whole object (`!ref:{first}`), or write the marker again with the selector set."
        ),
        loc,
    ))
}

/// Hoist whole-string `"${ref:path}"` values into `Value::Reference` before Pass-5 dotted expansion.
pub fn hoist_marker_placeholders(value: &mut Value) -> Result<(), ConfluidError> {
    match value {
        Value::Str(s) => {
            if let Some(whole) = whole_placeholder(s) {
                if MARKER_RESOLVERS.contains(&whole.name.as_str()) && whole.name != "clone" {
                    let path = whole.arg.as_deref().unwrap_or("").trim();
                    if path.is_empty() {
                        return Err(ConfluidError::config(
                            format!("${{{}:...}} needs a target path", whole.name),
                            None,
                        ));
                    }
                    *value = Value::Reference(ReferenceMarker::new(path));
                }
            }
            Ok(())
        }
        Value::Map(m) => {
            for v in m.values_mut() {
                hoist_marker_placeholders(v)?;
            }
            Ok(())
        }
        Value::Seq(items) => {
            for item in items.iter_mut() {
                hoist_marker_placeholders(item)?;
            }
            Ok(())
        }
        Value::Target(t) => {
            let mut g = t.write().unwrap_or_else(|e| e.into_inner());
            for v in g.kwargs.values_mut() {
                hoist_marker_placeholders(v)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn find_referent_in_maps(
    ref_marker: &ReferenceMarker,
    local: &ValueMap,
    root: &ValueMap,
) -> Option<Value> {
    let mut seen_paths = HashSet::new();
    let mut cur_path = ref_marker.path.clone();
    loop {
        if !seen_paths.insert(cur_path.clone()) {
            return None;
        }
        let mut found = None;
        for ctx in [local, root] {
            if let Some(v) = ctx.get_str(&cur_path) {
                if let Value::Reference(r) = v {
                    if r.path == cur_path && r.kwargs == ref_marker.kwargs {
                        continue;
                    }
                }
                found = Some(v.clone());
                break;
            }
        }
        match found? {
            Value::Reference(next_ref) => {
                cur_path = next_ref.path;
            }
            other => return Some(other),
        }
    }
}

/// Fold kwargs attached to any `ReferenceMarker` (`{_ref_: proto, k: 5}` or `a.ref_slot.k: 5`)
/// into the shared referent `TargetMarker`'s own kwargs before Pass 6.
pub fn fold_reference_kwargs(document: &mut ValueMap) -> Result<(), ConfluidError> {
    let root_snapshot = document.clone();

    fn walk_node(node: &mut Value, local: &ValueMap, root: &ValueMap) -> Result<(), ConfluidError> {
        match node {
            Value::Map(m) => {
                let local_snap = m.clone();
                for v in m.values_mut() {
                    walk_node(v, &local_snap, root)?;
                }
            }
            Value::Seq(items) => {
                for item in items.iter_mut() {
                    walk_node(item, local, root)?;
                }
            }
            Value::Reference(ref mut r) => {
                if r.kwargs.is_empty() {
                    return Ok(());
                }
                let Some(referent) = find_referent_in_maps(r, local, root) else {
                    return Ok(()); // Pass 7 raises the located ReferenceResolution error.
                };
                let Value::Target(target_arc) = referent else {
                    let mut keys: Vec<&str> = r.kwargs.keys().map(String::as_str).collect();
                    keys.sort_unstable();
                    return Err(ConfluidError::config(
                        format!(
                            "!ref:{} carries kwargs {keys:?}, but `{}` is a plain value, not a marker — a reference's kwargs tune the object the referent builds; write the value you want at `{}` instead",
                            r.path, r.path, r.path
                        ),
                        r.yaml_loc.as_ref(),
                    ));
                };
                let folded = std::mem::take(&mut r.kwargs);
                {
                    let mut g = target_arc.write().unwrap_or_else(|e| e.into_inner());
                    g.kwargs = deep_merge_kwargs(&g.kwargs, &folded);
                }
                let mut tgt_val = Value::Target(target_arc);
                walk_node(&mut tgt_val, root, root)?;
            }
            Value::Target(t) => {
                let mut kw_clone = {
                    let g = t.read().unwrap_or_else(|e| e.into_inner());
                    g.kwargs.clone()
                };
                let local_vm = crate::merger::string_map_to_value_map(&kw_clone);
                for v in kw_clone.values_mut() {
                    walk_node(v, &local_vm, root)?;
                }
                t.write().unwrap_or_else(|e| e.into_inner()).kwargs = kw_clone;
            }
            _ => {}
        }
        Ok(())
    }

    for v in document.values_mut() {
        walk_node(v, &root_snapshot, &root_snapshot)?;
    }
    Ok(())
}

/// Plain YAML scalar/collection coercion (`"42"` -> `Int(42)`, `"true"` -> `Bool(true)`, `"[1, 2]"` -> `Seq`),
/// never constructing Fluid markers (`ConfluidLoader` tags are NOT enabled here).
pub fn parse_value(raw: &str) -> Value {
    if raw.is_empty() {
        return Value::Str(String::new());
    }
    match raw.to_ascii_lowercase().as_str() {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        "null" | "none" | "~" => return Value::Null,
        _ => {}
    }
    if let Ok(i) = raw.parse::<i64>() {
        return Value::Int(i);
    }
    if let Ok(f) = raw.parse::<f64>() {
        if f.is_finite() {
            return Value::Float(f);
        }
    }
    crate::loader::parse_plain_yaml_scalar_or_collection(raw)
        .unwrap_or_else(|_| Value::Str(raw.to_string()))
}

fn is_embeddable_scalar(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.clone()),
        Value::Int(i) => Some(i.to_string()),
        Value::Float(f) => Some(f.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn expand_bare_env(text: &str) -> String {
    if !text.contains('$') {
        return text.to_string();
    }
    let bare_re = Regex::new(r"\$([A-Za-z_][A-Za-z0-9_]*)").expect("valid bare env regex");
    bare_re
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let var_name = &caps[1];
            std::env::var(var_name).unwrap_or_else(|_| caps[0].to_string())
        })
        .into_owned()
}

/// Pass-6 single-pass interpolation & marker-alias resolver.
pub struct Resolver {
    context: Value,
    seen_targets: HashSet<usize>,
    resolving_paths: HashSet<String>,
    /// The report pass 6 counts reads into: a top-level key a `${a.b}` placeholder read is used.
    report: Option<Arc<Mutex<ConfigurationReport>>>,
}

impl Resolver {
    /// Construct a `Resolver` bound to root `context`, counting its reads into the active report.
    pub fn new(context: Value) -> Self {
        Self {
            context,
            seen_targets: HashSet::new(),
            resolving_paths: HashSet::new(),
            report: current_report(),
        }
    }

    /// Count this resolver's reads into `report` instead of the active one (`configure`'s own report).
    pub(crate) fn with_report(mut self, report: Arc<Mutex<ConfigurationReport>>) -> Self {
        self.report = Some(report);
        self
    }

    /// A placeholder read the document's top-level `head`: the report counts that key as used.
    ///
    /// Registered as well as marked, since pass 6 runs before the engine registers the document's keys (the used
    /// flag survives that registration). Only when the value read is the top-level entry: a sibling key of the same
    /// name that answered the placeholder leaves the top-level key as unused as it was.
    fn report_top_level_read(&self, head: &str, ctx: &Value) {
        let Some(report) = &self.report else { return };
        let (Some(ctx_map), Some(root_map)) = (ctx.as_map(), self.context.as_map()) else {
            return;
        };
        if let Some(top) = root_map.get_str(head) {
            if ctx_map.get_str(head) == Some(top) {
                let mut report = report.lock().unwrap_or_else(|e| e.into_inner());
                report.add_config_keys([head]);
                report.mark_used(head);
            }
        }
    }

    /// Run Pass 6 over `value`.
    pub fn resolve(
        &mut self,
        value: &Value,
        local_context: Option<&Value>,
    ) -> Result<Value, ConfluidError> {
        match value {
            Value::Str(s) => {
                let out = self.interpolate(s, local_context)?;
                match out {
                    Value::Str(ref text) => {
                        if starts_with_marker_prefix(text) {
                            return Err(refuse_marker_string(text, "here"));
                        }
                        Ok(out)
                    }
                    Value::Target(_) | Value::Reference(_) => self.resolve(&out, local_context),
                    other => Ok(other),
                }
            }
            Value::Reference(r) => {
                if let Some(res) = self.resolve_ref(&r.path, local_context, Some(r))? {
                    if res.is_fluid() {
                        return self.resolve(&res, local_context);
                    }
                }
                Ok(Value::Reference(r.clone()))
            }
            Value::Target(t) => {
                self.interpolate_target_kwargs(t)?;
                Ok(Value::Target(t.clone()))
            }
            Value::Map(m) => {
                let local_val = Value::Map(m.clone());
                let mut out = ValueMap::with_capacity(m.len());
                for (k, v) in m {
                    out.insert(k.clone(), self.resolve(v, Some(&local_val))?);
                }
                Ok(Value::Map(out))
            }
            Value::Seq(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.resolve(item, local_context)?);
                }
                Ok(Value::Seq(out))
            }
            other => Ok(other.clone()),
        }
    }

    fn interpolate_target_kwargs(
        &mut self,
        target_arc: &SharedTarget,
    ) -> Result<(), ConfluidError> {
        let ptr = std::sync::Arc::as_ptr(target_arc) as usize;
        if !self.seen_targets.insert(ptr) {
            return Ok(());
        }
        let mut kw = target_arc
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .kwargs
            .clone();
        let local_val = Value::Map(crate::merger::string_map_to_value_map(&kw));
        for v in kw.values_mut() {
            *v = self.interpolate_only(v, Some(&local_val))?;
        }
        target_arc.write().unwrap_or_else(|e| e.into_inner()).kwargs = kw;
        Ok(())
    }

    fn interpolate_only(
        &mut self,
        value: &Value,
        local_context: Option<&Value>,
    ) -> Result<Value, ConfluidError> {
        match value {
            Value::Str(s) => {
                if starts_with_marker_prefix(s) {
                    return Err(refuse_marker_string(s, "inside a marker's own kwargs"));
                }
                self.interpolate(s, local_context)
            }
            Value::Reference(r) => Ok(Value::Reference(r.clone())),
            Value::Target(t) => {
                self.interpolate_target_kwargs(t)?;
                Ok(Value::Target(t.clone()))
            }
            Value::Map(m) => {
                let local_val = Value::Map(m.clone());
                let mut out = ValueMap::with_capacity(m.len());
                for (k, v) in m {
                    out.insert(k.clone(), self.interpolate_only(v, Some(&local_val))?);
                }
                Ok(Value::Map(out))
            }
            Value::Seq(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.interpolate_only(item, local_context)?);
                }
                Ok(Value::Seq(out))
            }
            other => Ok(other.clone()),
        }
    }

    fn resolve_ref(
        &self,
        ref_path: &str,
        local_context: Option<&Value>,
        exclude: Option<&ReferenceMarker>,
    ) -> Result<Option<Value>, ConfluidError> {
        let is_excluded = |v: &Value| -> bool {
            match (v, exclude) {
                (Value::Reference(found), Some(ex)) => {
                    found.path == ex.path && found.yaml_loc == ex.yaml_loc
                }
                _ => false,
            }
        };
        if let Some(local) = local_context {
            if let Some(val) = lookup_path(ref_path, local)? {
                if !is_excluded(&val) {
                    return Ok(Some(val));
                }
            }
        }
        if let Some(val) = lookup_path(ref_path, &self.context)? {
            if !is_excluded(&val) {
                return Ok(Some(val));
            }
        }
        let logger = get_logger("confluid.resolver");
        loggair::debug!(
            logger,
            "Reference not resolvable at this stage (deferred to flow): {ref_path}"
        );
        Ok(None)
    }

    fn marker_resolver(
        &self,
        name: &str,
        arg: Option<&str>,
    ) -> Result<Option<Value>, ConfluidError> {
        if !MARKER_RESOLVERS.contains(&name) {
            return Ok(None);
        }
        if name == "clone" {
            return Err(ConfluidError::config(
                "${clone:...} was removed — it had no users, and independence has one spelling: write the marker again. To SHARE one instance use ${ref:...}",
                None,
            ));
        }
        let path = arg.unwrap_or("").trim();
        if path.is_empty() {
            return Err(ConfluidError::config(
                format!("${{{name}:...}} needs a target path"),
                None,
            ));
        }
        Ok(Some(Value::Reference(ReferenceMarker::new(path))))
    }

    fn interpolate(
        &mut self,
        value: &str,
        local_context: Option<&Value>,
    ) -> Result<Value, ConfluidError> {
        if value.contains("$$") {
            let mut pieces = Vec::new();
            for part in value.split("$$") {
                pieces.push(self.substitute(part, local_context)?.0);
            }
            return Ok(Value::Str(pieces.join("$$")));
        }
        if !value.contains("${") {
            return Ok(Value::Str(expand_bare_env(value)));
        }
        if let Some(whole) = whole_placeholder(value) {
            if let Some(marker) = self.marker_resolver(&whole.name, whole.arg.as_deref())? {
                return Ok(marker);
            }
            let (resolved, found) =
                self.resolve_placeholder(&whole.name, whole.arg.as_deref(), local_context)?;
            return Ok(if found {
                resolved
            } else {
                Value::Str(value.to_string())
            });
        }
        Ok(Value::Str(self.substitute(value, local_context)?.0))
    }

    fn substitute(
        &mut self,
        value: &str,
        local_context: Option<&Value>,
    ) -> Result<(String, bool), ConfluidError> {
        let mut parts = Vec::new();
        let mut last = 0usize;
        let mut complete = true;
        for ph in find_placeholders(value) {
            let text = &value[ph.start..ph.end];
            if MARKER_RESOLVERS.contains(&ph.name.as_str()) {
                return Err(ConfluidError::config(
                    format!(
                        "{text} cannot be embedded in a string — a reference must be the whole value (got {value:?})"
                    ),
                    None,
                ));
            }
            parts.push(expand_bare_env(&value[last..ph.start]));
            let (resolved, found) =
                self.resolve_placeholder(&ph.name, ph.arg.as_deref(), local_context)?;
            if found {
                if let Some(scalar_s) = is_embeddable_scalar(&resolved) {
                    parts.push(scalar_s);
                } else {
                    parts.push(text.to_string());
                    complete = false;
                }
            } else {
                parts.push(text.to_string());
                complete = false;
            }
            last = ph.end;
        }
        parts.push(expand_bare_env(&value[last..]));
        Ok((parts.join(""), complete))
    }

    fn resolve_fallback(
        &mut self,
        text: &str,
        local_context: Option<&Value>,
    ) -> Result<(Value, bool), ConfluidError> {
        if !text.contains('$') {
            return Ok((parse_value(text), true));
        }
        for ph in find_placeholders(text) {
            if MARKER_RESOLVERS.contains(&ph.name.as_str()) {
                let slice = &text[ph.start..ph.end];
                return Err(ConfluidError::config(
                    format!(
                        "{slice} cannot be a fallback — a reference must be the whole value of a key (got the fallback {text:?})"
                    ),
                    None,
                ));
            }
        }
        if let Some(whole) = whole_placeholder(text) {
            return self.resolve_placeholder(&whole.name, whole.arg.as_deref(), local_context);
        }
        let (substituted, complete) = if text.contains("$$") {
            let mut pieces = Vec::new();
            let mut all_ok = true;
            for piece in text.split("$$") {
                let (s, ok) = self.substitute(piece, local_context)?;
                pieces.push(s);
                all_ok = all_ok && ok;
            }
            (pieces.join("$$"), all_ok)
        } else {
            self.substitute(text, local_context)?
        };
        if complete {
            Ok((parse_value(&substituted), true))
        } else {
            Ok((Value::Null, false))
        }
    }

    fn resolve_placeholder(
        &mut self,
        name: &str,
        default_val: Option<&str>,
        local_context: Option<&Value>,
    ) -> Result<(Value, bool), ConfluidError> {
        if name == HERE_RESOLVER {
            let arg = default_val.map(|arg| format!(":{arg}")).unwrap_or_default();
            return Err(ConfluidError::config(
                format!(
                    "${{{name}{arg}}} names the folder of the file it is written in, and this value was read from no file — write the path out, or load the file by its path"
                ),
                None,
            ));
        }
        if ENV_RESOLVERS.contains(&name) {
            let arg = default_val.unwrap_or("");
            let (var, has_comma, fallback) = match arg.split_once(',') {
                Some((v, f)) => (v.trim(), true, f.trim()),
                None => (arg.trim(), false, ""),
            };
            if let Ok(env_val) = std::env::var(var) {
                return Ok((parse_value(&env_val), true));
            }
            if has_comma && !fallback.is_empty() {
                return self.resolve_fallback(fallback, local_context);
            }
            if has_comma {
                return Ok((Value::Str(String::new()), true));
            }
            return Ok((Value::Null, false));
        }

        let is_cfg_path = name.contains('.') || name.contains('[');
        if is_cfg_path {
            let ctx_clone = self.context.clone();
            let candidates: [Option<&Value>; 2] = [local_context, Some(&ctx_clone)];
            for ctx_opt in candidates.into_iter().flatten() {
                if default_val.is_none() {
                    if let Some(blocked_at) = path_enters_marker(name, ctx_opt) {
                        return Err(ConfluidError::config(
                            format!(
                                "${{{name}}} reads into the marker at `{blocked_at}` — a marker's kwargs are not addressable by interpolation (the same rule that refuses !ref:{name}). Reference the whole object with ${{ref:{blocked_at}}}, or read the value where it is declared."
                            ),
                            None,
                        ));
                    }
                }
                if let Some(found) = lookup_path_found(name, ctx_opt)? {
                    self.report_top_level_read(&first_segment(name), ctx_opt);
                    if matches!(found, Value::Map(_) | Value::Seq(_)) {
                        if !self.resolving_paths.insert(name.to_string()) {
                            return Err(ConfluidError::config(
                                format!(
                                    "${{{name}}} is circular — the container it names is still being resolved through this very placeholder"
                                ),
                                None,
                            ));
                        }
                        let res = self.resolve(&found, local_context);
                        self.resolving_paths.remove(name);
                        return Ok((res?, true));
                    }
                    return Ok((found, true));
                }
            }
        } else if let Ok(env_val) = std::env::var(name) {
            return Ok((parse_value(&env_val), true));
        }

        if let Some(def) = default_val {
            return self.resolve_fallback(def, local_context);
        }
        Ok((Value::Null, false))
    }
}
