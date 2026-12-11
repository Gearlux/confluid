//! YAML event-stream parser (`saphyr-parser` with `keep_tags(true)`), dual-spelling IR composer
//! (tags `!class:`/`!partial:`/`!lazy:`/`!ref:`/`!scope:`/`!notscope:` + reserved keys `_target_`/
//! `_partial_`/`_ref_`/`_scope_`/`_notscope_`), 4-tier XDG path resolution, `texts=` held files,
//! alternating `include:` + `scopes` settle loop, and the ONE `load()` entry point.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use indexmap::IndexMap;
use loggair::get_logger;
use regex::Regex;
use saphyr_parser::{Event, Marker, Parser, ScalarStyle, Span};

use crate::engine::{materialize, settle};
use crate::error::{ConfluidError, YamlLoc};
use crate::fluid::{
    MapKey, ReferenceMarker, ScopeBlock, TargetMarker, Value, ValueMap, ValueMapExt,
};
use crate::keys::{
    is_include_key, DISCRIMINATORS, INCLUDE_KEY, NOTSCOPE_KEY, PARTIAL_KEY, REF_KEY,
    REMOVED_CLONE_KEY, REPEATED_INCLUDE_PREFIX, RESERVED_KEYS, SCOPE_KEY, TARGET_KEY,
};
use crate::merger::{deep_merge, document_copy, expand_dotted_keys};
use crate::packages::{is_package_reference, resolve_package_reference};
use crate::resolver::{
    fold_reference_kwargs, hoist_marker_placeholders, parse_value, split_inline_pairs, Resolver,
};
use crate::scopes::{
    extract_scope_aliases, normalize_active, parse_default_scopes, parse_scope_arg,
    refuse_undeclared_bare_scopes, resolve_scopes, DeclaredScopes,
};

const MAX_SETTLE_PASSES: usize = 10;
const CONFLUID_TAG_PREFIXES: &[&str; 6] = &[
    "!class:",
    "!partial:",
    "!lazy:",
    "!ref:",
    "!scope:",
    "!notscope:",
];

static APP_NAME: RwLock<Option<String>> = RwLock::new(None);

thread_local! {
    static INCLUDE_ACCUMULATOR: RefCell<Option<Vec<PathBuf>>> = const { RefCell::new(None) };
    static IMPORT_ACCUMULATOR: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static HELD_TEXTS: RefCell<Option<HashMap<PathBuf, String>>> = const { RefCell::new(None) };
}

/// Lifecycle stop stages for [`load_with`] (`"raw" | "document" | "settled" | "objects"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// Passes 1–3: parsed, `import:` consumed, `include:` spliced; `ScopeBlock`s still intact.
    Raw,
    /// Passes 1–6: scopes resolved, dotted keys expanded, `${...}` interpolated; markers un-settled.
    Document,
    /// Passes 1–7: broadcasts and `!ref:` settled onto `TargetMarker`s; zero live objects constructed.
    Settled,
    /// Passes 1–9: live objects constructed and post-order `solidify()` executed (default).
    #[default]
    Objects,
}

impl Stage {
    /// Parse `"raw" | "document" | "settled" | "objects"`, refusing unknown stage names.
    pub fn parse_stage(raw: &str) -> Result<Self, ConfluidError> {
        match raw {
            "raw" => Ok(Self::Raw),
            "document" => Ok(Self::Document),
            "settled" => Ok(Self::Settled),
            "objects" => Ok(Self::Objects),
            other => Err(ConfluidError::config(
                format!(
                    "load(until={other:?}): must be one of 'raw', 'document', 'settled', 'objects'"
                ),
                None,
            )),
        }
    }
}

/// Polymorphic input accepted by [`load`] and [`load_with`].
#[derive(Debug, Clone)]
pub enum LoadInput {
    /// String input: automatically probed as a file path (`.yaml`/`.yml`, `pkg://`, or search-tier hit)
    /// or parsed as inline YAML text.
    TextOrPath(String),
    /// Explicit filesystem path (always treated as a file).
    Path(PathBuf),
    /// Already-parsed `Value` tree (copied structurally on entry).
    Data(Value),
}

impl From<&str> for LoadInput {
    fn from(s: &str) -> Self {
        Self::TextOrPath(s.to_string())
    }
}

impl From<String> for LoadInput {
    fn from(s: String) -> Self {
        Self::TextOrPath(s)
    }
}

impl From<&String> for LoadInput {
    fn from(s: &String) -> Self {
        Self::TextOrPath(s.clone())
    }
}

impl From<&Path> for LoadInput {
    fn from(p: &Path) -> Self {
        Self::Path(p.to_path_buf())
    }
}

impl From<PathBuf> for LoadInput {
    fn from(p: PathBuf) -> Self {
        Self::Path(p)
    }
}

impl From<&PathBuf> for LoadInput {
    fn from(p: &PathBuf) -> Self {
        Self::Path(p.clone())
    }
}

impl From<Value> for LoadInput {
    fn from(v: Value) -> Self {
        Self::Data(v)
    }
}

impl From<&Value> for LoadInput {
    fn from(v: &Value) -> Self {
        Self::Data(v.clone())
    }
}

/// Options controlling [`load_with`] (`until`, `scopes`, `context`, `solidify`, `texts`).
#[derive(Debug, Clone)]
pub struct LoadOptions {
    /// Lifecycle stage to stop at (defaults to `Stage::Objects`).
    pub until: Stage,
    /// Optional explicit broadcast/interpolation context document.
    pub context: Option<Value>,
    /// Active scope strings (`"debug"`, `"framework=torch"`, etc.).
    pub scopes: Vec<String>,
    /// Whether Pass 9 `solidify()` runs when `until == Stage::Objects` (defaults to `true`).
    pub solidify: bool,
    /// Optional unsaved in-memory file overrides keyed by path.
    pub texts: Option<HashMap<PathBuf, String>>,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            until: Stage::Objects,
            context: None,
            scopes: Vec::new(),
            solidify: true,
            texts: None,
        }
    }
}

impl LoadOptions {
    /// Set target [`Stage`].
    pub fn until(mut self, stage: Stage) -> Self {
        self.until = stage;
        self
    }

    /// Set active `scopes`.
    pub fn scopes<I, S>(mut self, scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// Set explicit `context`.
    pub fn context(mut self, ctx: Value) -> Self {
        self.context = Some(ctx);
        self
    }

    /// Set `solidify` flag.
    pub fn solidify(mut self, solidify: bool) -> Self {
        self.solidify = solidify;
        self
    }

    /// Set held in-memory `texts`.
    pub fn texts<I, P, S>(mut self, texts: I) -> Self
    where
        I: IntoIterator<Item = (P, S)>,
        P: Into<PathBuf>,
        S: Into<String>,
    {
        let mut map = HashMap::new();
        for (p, s) in texts {
            map.insert(p.into(), s.into());
        }
        self.texts = Some(map);
        self
    }
}

/// Set the process-wide application name used for XDG config-file lookup.
pub fn set_app_name(name: Option<&str>) {
    let mut g = APP_NAME.write().unwrap_or_else(|e| e.into_inner());
    *g = name.map(str::to_string);
}

/// Return the application name set via [`set_app_name`], or `None`.
pub fn get_app_name() -> Option<String> {
    APP_NAME.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Capture `import:` directives consumed during `f` (used by `hydraide::emit`).
pub(crate) fn with_import_accumulator<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let prev = IMPORT_ACCUMULATOR.with(|c| c.replace(Some(Vec::new())));
    struct Guard(Option<Vec<String>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            IMPORT_ACCUMULATOR.with(|c| {
                *c.borrow_mut() = self.0.take();
            });
        }
    }
    let out = f();
    let collected = IMPORT_ACCUMULATOR
        .with(|c| c.borrow().clone())
        .unwrap_or_default();
    let _g = Guard(prev);
    (out, collected)
}

fn expand_tilde(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = s.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    p.to_path_buf()
}

fn normalize_abs_path(p: &Path) -> PathBuf {
    let expanded = expand_tilde(p);
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(expanded)
    };
    if let Ok(canon) = fs::canonicalize(&abs) {
        return canon;
    }
    // Lexically normalize `.` and `..` when the file does not exist on disk (e.g. `texts=`).
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn xdg_base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let xdg_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "~/.config".to_string());
    dirs.push(expand_tilde(Path::new(&xdg_home)));

    let xdg_dirs = std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/etc/xdg".to_string());
    for entry in xdg_dirs.split(':') {
        if !entry.is_empty() {
            dirs.push(expand_tilde(Path::new(entry)));
        }
    }
    dirs
}

fn search_candidates(rel: &Path, base_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(bd) = base_dir {
        candidates.push(bd.join(rel));
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    candidates.push(cwd.join(rel));
    candidates.push(cwd.join("config").join(rel));
    let app = get_app_name();
    for base in xdg_base_dirs() {
        if let Some(ref name) = app {
            candidates.push(base.join(name).join(rel));
            candidates.push(base.join("confluid").join(rel));
        } else {
            candidates.push(base.join(rel));
        }
    }
    candidates
}

fn held_text_for(path: &Path) -> Option<String> {
    let norm = normalize_abs_path(path);
    HELD_TEXTS.with(|cell| cell.borrow().as_ref().and_then(|m| m.get(&norm).cloned()))
}

fn path_exists(path: &Path) -> bool {
    path.exists() || held_text_for(path).is_some()
}

/// Resolve a config-file path through `pkg://` or the 4-tier XDG search order.
pub fn resolve_config_path(
    path_str: &str,
    base_dir: Option<&Path>,
) -> Result<PathBuf, ConfluidError> {
    if is_package_reference(path_str) {
        return resolve_package_reference(path_str, None);
    }
    let rel = expand_tilde(Path::new(path_str));
    if rel.is_absolute() {
        return Ok(rel);
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    for cand in search_candidates(&rel, base_dir) {
        if path_exists(&cand) {
            if cand != rel && cand != cwd.join(&rel) {
                let logger = get_logger("confluid.loader");
                loggair::debug!(
                    logger,
                    "resolved config path {:?} -> {}",
                    rel,
                    cand.display()
                );
            }
            return Ok(cand);
        }
    }
    Ok(rel)
}

fn record_loaded_path(path: &Path) {
    INCLUDE_ACCUMULATOR.with(|cell| {
        if let Some(ref mut vec) = *cell.borrow_mut() {
            vec.push(path.to_path_buf());
        }
    });
}

fn names_a_file(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_package_reference(text) {
        return true;
    }
    if text.contains('\n') || text.contains(':') {
        return false;
    }
    if text.ends_with(".yaml") || text.ends_with(".yml") {
        return true;
    }
    if text.len() >= 255 {
        return false;
    }
    resolve_config_path(text, None).is_ok_and(|p| path_exists(&p))
}

// ===========================================================================
// `saphyr-parser` Event -> AST -> Confluid `Value` Composer
// ===========================================================================

#[derive(Debug, Clone)]
enum YamlAst {
    Scalar {
        text: String,
        style: ScalarStyle,
        tag: Option<String>,
        anchor_id: usize,
        loc: YamlLoc,
    },
    Seq {
        items: Vec<YamlAst>,
        tag: Option<String>,
        anchor_id: usize,
        loc: YamlLoc,
    },
    Map {
        entries: Vec<(YamlAst, YamlAst)>,
        tag: Option<String>,
        anchor_id: usize,
        loc: YamlLoc,
    },
    Alias {
        anchor_id: usize,
        loc: YamlLoc,
    },
}

impl YamlAst {
    fn loc(&self) -> &YamlLoc {
        match self {
            Self::Scalar { loc, .. }
            | Self::Seq { loc, .. }
            | Self::Map { loc, .. }
            | Self::Alias { loc, .. } => loc,
        }
    }

    fn tag_str(&self) -> Option<&str> {
        match self {
            Self::Scalar { tag, .. } | Self::Seq { tag, .. } | Self::Map { tag, .. } => {
                tag.as_deref()
            }
            Self::Alias { .. } => None,
        }
    }

    fn anchor_id(&self) -> usize {
        match self {
            Self::Scalar { anchor_id, .. }
            | Self::Seq { anchor_id, .. }
            | Self::Map { anchor_id, .. } => *anchor_id,
            Self::Alias { .. } => 0,
        }
    }
}

fn span_to_loc(span: &Span, file: &Option<String>) -> YamlLoc {
    YamlLoc::new(file.clone(), span.start.line(), span.start.col() + 1)
}

/// Pre-encode commas inside unquoted `!class:Name(a=1,b=2)` / `!partial:` / `!lazy:` tags as `%2C`
/// so YAML 1.2's `saphyr-parser` accepts YAML 1.1 inline-kwarg tags identically to PyYAML.
fn escape_inline_tag_commas(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('!') || !text.contains('(') || !text.contains(',') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0usize;
        let mut quote: Option<char> = None;
        while i < chars.len() {
            let ch = chars[i];
            if let Some(q) = quote {
                out.push(ch);
                if ch == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if ch == '\'' || ch == '"' {
                quote = Some(ch);
                out.push(ch);
                i += 1;
                continue;
            }
            if ch == '#' && (i == 0 || chars[i - 1].is_whitespace()) {
                for &rest_ch in &chars[i..] {
                    out.push(rest_ch);
                }
                break;
            }
            if ch == '!' {
                let rem: String = chars[i..].iter().collect();
                if rem.starts_with("!class:")
                    || rem.starts_with("!partial:")
                    || rem.starts_with("!lazy:")
                {
                    let token_len = chars[i..].iter().take_while(|c| !c.is_whitespace()).count();
                    let token: String = chars[i..i + token_len].iter().collect();
                    if token.contains('(') && token.contains(',') {
                        out.push_str(&token.replace(',', "%2C"));
                        i += token_len;
                        continue;
                    }
                }
            }
            out.push(ch);
            i += 1;
        }
    }
    std::borrow::Cow::Owned(out)
}

fn unescape_tag_str(handle: &str, suffix: &str) -> String {
    format!("{handle}{}", suffix.replace("%2C", ",").replace("%2c", ","))
}

fn parse_yaml_events_to_ast(
    text: &str,
    file: Option<String>,
) -> Result<(Option<YamlAst>, HashMap<usize, YamlAst>), ConfluidError> {
    let prepped = escape_inline_tag_commas(text);
    let mut parser = Parser::new_from_str(&prepped).keep_tags(true);
    let mut anchors: HashMap<usize, YamlAst> = HashMap::new();
    let mut events = Vec::new();

    for item in &mut parser {
        match item {
            Ok(ev) => events.push(ev),
            Err(scan_err) => {
                let m = scan_err.marker();
                let loc = YamlLoc::new(file.clone(), m.line(), m.col() + 1);
                return Err(ConfluidError::config(
                    format!("YAML syntax error: {scan_err}"),
                    Some(&loc),
                ));
            }
        }
    }

    place_at_properties(&prepped, &mut events);

    let mut idx = 0usize;
    while idx < events.len() {
        match events[idx].0 {
            Event::StreamStart | Event::DocumentStart(_) => idx += 1,
            _ => break,
        }
    }
    if idx >= events.len() || matches!(events[idx].0, Event::DocumentEnd | Event::StreamEnd) {
        return Ok((None, anchors));
    }

    fn build_node(
        events: &[(Event<'_>, Span)],
        idx: &mut usize,
        file: &Option<String>,
        anchors: &mut HashMap<usize, YamlAst>,
    ) -> Result<YamlAst, ConfluidError> {
        let (ref ev, ref span) = events[*idx];
        let loc = span_to_loc(span, file);
        *idx += 1;

        let node = match ev {
            Event::Scalar(val, style, anchor_id, tag_opt) => {
                let tag = tag_opt
                    .as_ref()
                    .map(|t| unescape_tag_str(&t.handle, &t.suffix));
                YamlAst::Scalar {
                    text: val.to_string(),
                    style: *style,
                    tag,
                    anchor_id: *anchor_id,
                    loc,
                }
            }
            Event::Alias(anchor_id) => YamlAst::Alias {
                anchor_id: *anchor_id,
                loc,
            },
            Event::SequenceStart(anchor_id, tag_opt) => {
                let tag = tag_opt
                    .as_ref()
                    .map(|t| unescape_tag_str(&t.handle, &t.suffix));
                let mut items = Vec::new();
                while *idx < events.len() && !matches!(events[*idx].0, Event::SequenceEnd) {
                    items.push(build_node(events, idx, file, anchors)?);
                }
                if *idx < events.len() {
                    *idx += 1; // consume SequenceEnd
                }
                YamlAst::Seq {
                    items,
                    tag,
                    anchor_id: *anchor_id,
                    loc,
                }
            }
            Event::MappingStart(anchor_id, tag_opt) => {
                let tag = tag_opt
                    .as_ref()
                    .map(|t| unescape_tag_str(&t.handle, &t.suffix));
                let mut entries = Vec::new();
                while *idx < events.len() && !matches!(events[*idx].0, Event::MappingEnd) {
                    let k = build_node(events, idx, file, anchors)?;
                    let v = build_node(events, idx, file, anchors)?;
                    entries.push((k, v));
                }
                if *idx < events.len() {
                    *idx += 1; // consume MappingEnd
                }
                number_repeated_includes(&mut entries);
                YamlAst::Map {
                    entries,
                    tag,
                    anchor_id: *anchor_id,
                    loc,
                }
            }
            other => {
                return Err(ConfluidError::config(
                    format!("unexpected YAML event: {other:?}"),
                    Some(&loc),
                ));
            }
        };

        let aid = node.anchor_id();
        if aid > 0 {
            anchors.insert(aid, node.clone());
        }
        Ok(node)
    }

    let root = build_node(&events, &mut idx, &file, &mut anchors)?;
    Ok((Some(root), anchors))
}

/// Keep EVERY `include:` of one mapping's `entries`, each where it was written: the second (third, …) key is
/// renamed `include\0<n>` ([`REPEATED_INCLUDE_PREFIX`]) before the mapping is built, so YAML's one key per name
/// loses none of them and the map keeps their order — the order [`splice_includes`] pastes them in. A mapping may
/// then include a base first, override it, and include another file last:
///
/// ```yaml
/// include: base.yaml            # pasted here: everything below overrides it
/// lr: 0.3
/// include: mine.settings.yaml   # pasted here: it overrides everything above
/// ```
///
/// Not a new precedence rule: each include is pasted at its line, as one `include:` always was. Only a plain
/// (string) `include` key is numbered; a run twice over the same entries finds the repeats numbered already.
fn number_repeated_includes(entries: &mut [(YamlAst, YamlAst)]) {
    let mut seen = 0usize;
    for (key, _) in entries.iter_mut() {
        let YamlAst::Scalar { text, tag, .. } = key else {
            continue;
        };
        if !matches!(
            tag.as_deref(),
            None | Some("!!str" | "tag:yaml.org,2002:str")
        ) {
            continue;
        }
        if text == INCLUDE_KEY {
            seen += 1;
            if seen > 1 {
                *text = format!("{REPEATED_INCLUDE_PREFIX}{seen}");
            }
        } else if text.starts_with(REPEATED_INCLUDE_PREFIX) {
            seen += 1;
        }
    }
}

/// Place every tagged or anchored node where its first property — its anchor, else its tag — is
/// written, as PyYAML's `start_mark` does. The parser places a block mapping at its first key, a
/// flow collection after its opening bracket and a tagged empty scalar at the next token, so an
/// error about `op: !class:Typo {}` named the column after `{` instead of the tag's.
fn place_at_properties(text: &str, events: &mut [(Event<'_>, Span)]) {
    let chars: Vec<char> = text.chars().collect();
    for (event, span) in events.iter_mut() {
        let (anchored, tag, opens) = match event {
            Event::Scalar(_, _, anchor, tag) => (*anchor != 0, tag.as_ref(), false),
            Event::MappingStart(anchor, tag) | Event::SequenceStart(anchor, tag) => {
                (*anchor != 0, tag.as_ref(), true)
            }
            _ => continue,
        };
        let suffix = tag.map(|tag| tag.suffix.as_str());
        if !anchored && suffix.is_none() {
            continue;
        }
        if let Some(at) = properties_start(&chars, span.start.index(), suffix, anchored, opens) {
            let line = 1 + chars[..at].iter().filter(|ch| **ch == '\n').count();
            let line_start = chars[..at]
                .iter()
                .rposition(|ch| *ch == '\n')
                .map_or(0, |newline| newline + 1);
            span.start = Marker::new(at, line, at - line_start);
        }
    }
}

/// The char index where a node's properties start: walking back from where the parser placed
/// the node, over whitespace (and a flow collection's opening bracket), the tag ending in
/// `suffix`, then the anchor. A token starts after whitespace or a flow indicator (`[`, `{`,
/// `,`): a marker written first in a flow sequence, `[!class:X {}]`, is placed at its tag. `None` when the text before is not those properties.
fn properties_start(
    chars: &[char],
    start: usize,
    suffix: Option<&str>,
    anchored: bool,
    opens: bool,
) -> Option<usize> {
    let mut at = start.min(chars.len());
    if opens && at > 0 && matches!(chars[at - 1], '{' | '[') {
        at -= 1;
    }
    let (mut want_tag, mut want_anchor, mut found) = (suffix, anchored, None);
    loop {
        let mut end = at;
        while end > 0 && chars[end - 1].is_whitespace() {
            end -= 1;
        }
        let mut begin = end;
        while begin > 0
            && !chars[begin - 1].is_whitespace()
            && !matches!(chars[begin - 1], '[' | '{' | ',')
        {
            begin -= 1;
        }
        let token: String = chars[begin..end].iter().collect();
        let is_tag = want_tag.is_some_and(|s| token.starts_with('!') && token.ends_with(s));
        let is_anchor = want_anchor && token.len() > 1 && token.starts_with('&');
        if is_tag {
            want_tag = None;
        } else if is_anchor {
            want_anchor = false;
        } else {
            return found;
        }
        found = Some(begin);
        at = begin;
    }
}

fn is_merge_key_ast(node: &YamlAst) -> bool {
    match node {
        YamlAst::Scalar {
            text, style, tag, ..
        } => {
            (*style == ScalarStyle::Plain && text == "<<" && tag.is_none())
                || tag.as_deref() == Some("tag:yaml.org,2002:merge")
        }
        _ => false,
    }
}

fn parse_yaml11_plain_scalar(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Value::Null,
        "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => {
            return Value::Bool(true);
        }
        "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => {
            return Value::Bool(false);
        }
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => {
            return Value::Float(f64::INFINITY);
        }
        "-.inf" | "-.Inf" | "-.INF" => return Value::Float(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => return Value::Float(f64::NAN),
        _ => {}
    }

    let clean_num = text.replace('_', "");
    if let Some(hex) = clean_num
        .strip_prefix("0x")
        .or_else(|| clean_num.strip_prefix("0X"))
    {
        if let Ok(i) = i64::from_str_radix(hex, 16) {
            return Value::Int(i);
        }
    }
    if let Some(oct) = clean_num
        .strip_prefix("0o")
        .or_else(|| clean_num.strip_prefix("0O"))
    {
        if let Ok(i) = i64::from_str_radix(oct, 8) {
            return Value::Int(i);
        }
    }
    // YAML 1.1 leading-zero octal (`010` -> `8`) when all octal digits.
    if clean_num.len() > 1
        && clean_num.starts_with('0')
        && clean_num[1..].bytes().all(|b| (b'0'..=b'7').contains(&b))
    {
        if let Ok(i) = i64::from_str_radix(&clean_num[1..], 8) {
            return Value::Int(i);
        }
    }
    if let Ok(i) = clean_num.parse::<i64>() {
        return Value::Int(i);
    }
    if clean_num.contains('.') || clean_num.contains('e') || clean_num.contains('E') {
        if let Ok(f) = clean_num.parse::<f64>() {
            if f.is_finite() {
                return Value::Float(f);
            }
        }
    }
    Value::Str(text.to_string())
}

fn scalar_ast_to_map_key(node: &YamlAst) -> Result<(MapKey, &'static str, String), ConfluidError> {
    match node {
        YamlAst::Scalar {
            text,
            style,
            tag,
            loc,
            ..
        } => {
            if let Some(t) = tag {
                if t.starts_with('!') && t != "!!str" && t != "!!int" {
                    return Err(ConfluidError::config(
                        format!("unsupported tag {t:?} on mapping key"),
                        Some(loc),
                    ));
                }
            }
            if *style == ScalarStyle::Plain && tag.as_deref() != Some("!!str") {
                if let Value::Int(i) = parse_yaml11_plain_scalar(text) {
                    return Ok((MapKey::Int(i), "int", i.to_string()));
                }
            }
            Ok((MapKey::Str(text.clone()), "str", text.clone()))
        }
        other => Err(ConfluidError::config(
            "mapping keys must be scalars",
            Some(other.loc()),
        )),
    }
}

/// Parse a plain YAML snippet (used by `resolver::parse_value`) WITHOUT enabling Confluid custom tags.
pub(crate) fn parse_plain_yaml_scalar_or_collection(raw: &str) -> Result<Value, ConfluidError> {
    let (Some(ast), anchors) = parse_yaml_events_to_ast(raw, None)? else {
        return Ok(Value::Null);
    };
    let mut composer = Composer {
        anchors: &anchors,
        built_anchors: HashMap::new(),
        allow_confluid_tags: false,
    };
    composer.compose(&ast)
}

struct Composer<'a> {
    anchors: &'a HashMap<usize, YamlAst>,
    built_anchors: HashMap<usize, Value>,
    allow_confluid_tags: bool,
}

impl<'a> Composer<'a> {
    fn deref_ast<'b>(&'b self, node: &'b YamlAst) -> Result<&'b YamlAst, ConfluidError> {
        let mut cur = node;
        let mut hops = 0usize;
        while let YamlAst::Alias { anchor_id, loc } = cur {
            hops += 1;
            if hops > 64 {
                return Err(ConfluidError::config("circular YAML alias", Some(loc)));
            }
            cur = self.anchors.get(anchor_id).ok_or_else(|| {
                ConfluidError::config(format!("unknown YAML alias id {anchor_id}"), Some(loc))
            })?;
        }
        Ok(cur)
    }

    fn refuse_malformed_keys(&self, entries: &[(YamlAst, YamlAst)]) -> Result<(), ConfluidError> {
        // 1. Duplicate keys (`(kind, text)` identity; `<<` merge keys skipped).
        let mut seen: HashMap<(&'static str, String), usize> = HashMap::new();
        for (k_ast, _) in entries {
            let k_resolved = self.deref_ast(k_ast)?;
            if is_merge_key_ast(k_resolved) {
                continue;
            }
            let (_, kind, val_text) = scalar_ast_to_map_key(k_resolved)?;
            if let Some(&first_line) = seen.get(&(kind, val_text.clone())) {
                return Err(ConfluidError::config(
                    format!(
                        "duplicate key {val_text:?} at {} (first written at line {first_line}) — YAML requires a mapping's keys to be unique. Keeping the last value silently discards the first, which is what PyYAML would do.",
                        k_ast.loc().format_short()
                    ),
                    Some(k_ast.loc()),
                ));
            }
            seen.insert((kind, val_text), k_ast.loc().line);
        }

        if !self.allow_confluid_tags {
            return Ok(());
        }

        // 2. Reserved key in dotted segment (`model._target_: Widget`) + 3. Empty dotted segment (`a..b`).
        for (k_ast, _) in entries {
            let k_resolved = self.deref_ast(k_ast)?;
            if is_merge_key_ast(k_resolved) {
                continue;
            }
            if let YamlAst::Scalar { text, .. } = k_resolved {
                if text.contains('.') {
                    if let Some(offending) = text.split('.').find(|seg| RESERVED_KEYS.contains(seg))
                    {
                        let head = text.split('.').next().unwrap_or(text);
                        return Err(ConfluidError::config(
                            format!(
                                "{text:?} at {} puts the reserved key {offending:?} inside a DOTTED key. Reserved keys are read when the document is parsed and dotted keys are expanded afterwards, so this can never become a marker — write it as a nested block instead ({head}: with {offending}: under it)",
                                k_ast.loc().format_short()
                            ),
                            Some(k_ast.loc()),
                        ));
                    }
                    if text.split('.').any(str::is_empty) {
                        return Err(ConfluidError::config(
                            format!(
                                "key {text:?} at {} has an EMPTY dotted segment — expansion would create a '' key nothing can address. Remove the stray dot.",
                                k_ast.loc().format_short()
                            ),
                            Some(k_ast.loc()),
                        ));
                    }
                }
            }
        }

        // 4. `<<: *anchor` merging a Confluid-tagged node (PA21).
        for (k_ast, v_ast) in entries {
            let k_resolved = self.deref_ast(k_ast)?;
            if !is_merge_key_ast(k_resolved) {
                continue;
            }
            let v_resolved = self.deref_ast(v_ast)?;
            let sources: Vec<&YamlAst> = match v_resolved {
                YamlAst::Seq { items, .. } => items.iter().collect(),
                other => vec![other],
            };
            for src in sources {
                let real_src = self.deref_ast(src)?;
                if let Some(t) = real_src.tag_str() {
                    if CONFLUID_TAG_PREFIXES.iter().any(|p| t.starts_with(p))
                        || t == "!class"
                        || t == "!ref"
                    {
                        return Err(ConfluidError::config(
                            format!(
                                "<<: at {} merges a node tagged {t:?} — a YAML merge copies keys, never a tag, so the result would silently be a plain dict, not a marker. Anchor the reserved-key spelling (_target_: ...) instead.",
                                k_ast.loc().format_short()
                            ),
                            Some(k_ast.loc()),
                        ));
                    }
                }
            }
        }

        Ok(())
    }

    fn node_key_names(
        &self,
        node: &YamlAst,
        seen_ptrs: &mut BTreeSet<usize>,
    ) -> Result<BTreeSet<String>, ConfluidError> {
        let real = self.deref_ast(node)?;
        let ptr = std::ptr::from_ref(real) as usize;
        if !seen_ptrs.insert(ptr) {
            return Ok(BTreeSet::new());
        }
        let mut names = BTreeSet::new();
        if let YamlAst::Map { entries, .. } = real {
            for (k_ast, v_ast) in entries {
                let kr = self.deref_ast(k_ast)?;
                if is_merge_key_ast(kr) {
                    let vr = self.deref_ast(v_ast)?;
                    match vr {
                        YamlAst::Seq { items, .. } => {
                            for item in items {
                                names.extend(self.node_key_names(item, seen_ptrs)?);
                            }
                        }
                        other => {
                            names.extend(self.node_key_names(other, seen_ptrs)?);
                        }
                    }
                } else if let YamlAst::Scalar { text, .. } = kr {
                    names.insert(text.clone());
                }
            }
        }
        Ok(names)
    }

    fn construct_merged_entries(
        &mut self,
        entries: &[(YamlAst, YamlAst)],
        seen_merge_ptrs: &mut BTreeSet<usize>,
    ) -> Result<ValueMap, ConfluidError> {
        let mut inherited = ValueMap::new();
        let mut explicit = ValueMap::new();

        for (k_ast, v_ast) in entries {
            let kr = self.deref_ast(k_ast)?.clone();
            if is_merge_key_ast(&kr) {
                let vr = self.deref_ast(v_ast)?.clone();
                let sources: Vec<YamlAst> = match vr {
                    YamlAst::Seq { items, .. } => items,
                    other => vec![other],
                };
                for src in sources {
                    let real_src = self.deref_ast(&src)?.clone();
                    let src_ptr = match &src {
                        YamlAst::Alias { anchor_id, .. } => *anchor_id,
                        other => std::ptr::from_ref(other) as usize,
                    };
                    if !seen_merge_ptrs.insert(src_ptr) {
                        continue;
                    }
                    let YamlAst::Map {
                        entries: sub_entries,
                        ..
                    } = real_src
                    else {
                        return Err(ConfluidError::config(
                            "expected a mapping or list of mappings for merge key '<<'",
                            Some(v_ast.loc()),
                        ));
                    };
                    let sub_map = self.construct_merged_entries(&sub_entries, seen_merge_ptrs)?;
                    // Earlier `<<` sources win over later `<<` sources per YAML merge spec.
                    for (sk, sv) in sub_map {
                        inherited.entry(sk).or_insert(sv);
                    }
                    seen_merge_ptrs.remove(&src_ptr);
                }
            } else {
                let (mk, _, _) = scalar_ast_to_map_key(&kr)?;
                let val = self.compose(v_ast)?;
                explicit.insert(mk, val);
            }
        }

        let mut out = inherited;
        for (ek, ev) in explicit {
            out.insert(ek, ev);
        }
        Ok(out)
    }

    fn reserved_to_marker(&self, map: ValueMap, loc: &YamlLoc) -> Result<Value, ConfluidError> {
        let mut str_map: IndexMap<String, Value> = IndexMap::with_capacity(map.len());
        for (k, v) in map {
            str_map.insert(k.to_key_string(), v);
        }

        if str_map.contains_key(REMOVED_CLONE_KEY) {
            return Err(ConfluidError::config(
                format!(
                    "{REMOVED_CLONE_KEY} was removed — it had no users, and independence has one spelling: write the marker again. To SHARE one instance use {REF_KEY} / ${{ref:...}}"
                ),
                Some(loc),
            ));
        }

        let mut present: Vec<&str> = DISCRIMINATORS
            .iter()
            .copied()
            .filter(|k| str_map.contains_key(*k))
            .collect();
        if present.len() > 1 {
            present.sort_unstable();
            return Err(ConfluidError::config(
                format!(
                    "Conflicting reserved keys in one mapping: {}",
                    present.join(", ")
                ),
                Some(loc),
            ));
        }
        if present.is_empty() {
            let mut extra: Vec<&str> = RESERVED_KEYS
                .iter()
                .copied()
                .filter(|k| str_map.contains_key(*k))
                .collect();
            extra.sort_unstable();
            return Err(ConfluidError::config(
                format!(
                    "{} needs {TARGET_KEY} in the same mapping — it modifies CONSTRUCTION, and {TARGET_KEY} is the only key that constructs",
                    extra.join(", ")
                ),
                Some(loc),
            ));
        }

        let key = present[0];
        let mut body = IndexMap::new();
        for (k, v) in &str_map {
            if !RESERVED_KEYS.contains(&k.as_str()) {
                body.insert(k.clone(), v.clone());
            }
        }

        // P10: `_partial_` pairs with `_target_` ONLY — checked right here before branches!
        if str_map.contains_key(PARTIAL_KEY) && key != TARGET_KEY {
            let where_hint = if key == REF_KEY {
                format!("put it on the node {key} points at")
            } else {
                format!("put it on the marker inside the {key} block")
            };
            return Err(ConfluidError::config(
                format!(
                    "{PARTIAL_KEY} only modifies {TARGET_KEY}, but this mapping carries {key} — {where_hint}. Deferral is a property of the node being CONSTRUCTED (e.g. proto: {{{TARGET_KEY}: X, {PARTIAL_KEY}: true}} then opt: {{{REF_KEY}: proto}})"
                ),
                Some(loc),
            ));
        }

        if key == SCOPE_KEY || key == NOTSCOPE_KEY {
            let spec = str_map.get(key).cloned().unwrap_or(Value::Null);
            let Value::Map(spec_map) = spec else {
                return Err(ConfluidError::config(
                    format!(
                        "{key} must be a non-empty mapping of dimension to value (e.g. {{framework: keras}}, or {{debug: }} for a boolean) — got {}",
                        spec.short_display()
                    ),
                    Some(loc),
                ));
            };
            if spec_map.is_empty() {
                return Err(ConfluidError::config(
                    format!(
                        "{key} must be a non-empty mapping of dimension to value (e.g. {{framework: keras}}, or {{debug: }} for a boolean)"
                    ),
                    Some(loc),
                ));
            }
            let mut dims = IndexMap::new();
            for (dk, dv) in spec_map {
                let Some(dim_raw) = dk.as_str() else {
                    return Err(ConfluidError::config(
                        format!("{key} dimension names must be non-empty strings (got {dk})"),
                        Some(loc),
                    ));
                };
                let dim = dim_raw.trim();
                if dim.is_empty() {
                    return Err(ConfluidError::config(
                        format!("{key} dimension names must be non-empty strings"),
                        Some(loc),
                    ));
                }
                match dv {
                    Value::Null => {
                        dims.insert(dim.to_string(), None);
                    }
                    Value::Str(s) => {
                        dims.insert(dim.to_string(), Some(s));
                    }
                    Value::Bool(b) => {
                        return Err(ConfluidError::config(
                            format!(
                                "{key} value for {dim:?} is the YAML boolean {b:?} — quote it ({{{dim}: \"{}\"}}), or use {{{dim}: }} for a boolean DIMENSION with no value",
                                if b { "true" } else { "false" }
                            ),
                            Some(loc),
                        ));
                    }
                    other => {
                        let type_name = match other {
                            Value::Int(_) => "int",
                            Value::Float(_) => "float",
                            _ => "non-string",
                        };
                        return Err(ConfluidError::config(
                            format!(
                                "{key} value for {dim:?} is the YAML {type_name} {} — quote it ({{{dim}: \"{}\"}}) so it matches the activation string a CLI passes and the text the tag spelling keeps",
                                other.short_display(),
                                other.short_display()
                            ),
                            Some(loc),
                        ));
                    }
                }
            }
            let body_vm = crate::merger::string_map_to_value_map(&body);
            return Ok(Value::Scope(ScopeBlock {
                dims,
                negate: key == NOTSCOPE_KEY,
                contents: Box::new(Value::Map(body_vm)),
                yaml_loc: Some(loc.clone()),
            }));
        }

        if key == REF_KEY {
            let path_val = str_map.get(REF_KEY).cloned().unwrap_or(Value::Null);
            let Value::Str(path_s) = path_val else {
                return Err(ConfluidError::config(
                    format!(
                        "{REF_KEY} must be a non-empty string path (got {})",
                        path_val.short_display()
                    ),
                    Some(loc),
                ));
            };
            if path_s.trim().is_empty() {
                return Err(ConfluidError::config(
                    format!("{REF_KEY} must be a non-empty string path"),
                    Some(loc),
                ));
            }
            return Ok(Value::Reference(ReferenceMarker {
                path: path_s.trim().to_string(),
                kwargs: body,
                yaml_loc: Some(loc.clone()),
            }));
        }

        // `TARGET_KEY`
        let path_val = str_map.get(TARGET_KEY).cloned().unwrap_or(Value::Null);
        let Value::Str(path_s) = path_val else {
            return Err(ConfluidError::config(
                format!(
                    "{TARGET_KEY} must be a non-empty string (got {})",
                    path_val.short_display()
                ),
                Some(loc),
            ));
        };
        if path_s.trim().is_empty() {
            return Err(ConfluidError::config(
                format!("{TARGET_KEY} must be a non-empty string"),
                Some(loc),
            ));
        }
        let partial = match str_map.get(PARTIAL_KEY) {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(other) => {
                return Err(ConfluidError::config(
                    format!(
                        "{PARTIAL_KEY} must be true or false (got {})",
                        other.short_display()
                    ),
                    Some(loc),
                ));
            }
        };
        let mut marker = if partial {
            TargetMarker::new_partial(path_s.trim())
        } else {
            TargetMarker::new_target(path_s.trim())
        };
        marker.kwargs = body;
        marker.yaml_loc = Some(loc.clone());
        Ok(Value::Target(Arc::new(RwLock::new(marker))))
    }

    fn parse_inline_kwargs(
        &self,
        args_str: &str,
        loc: &YamlLoc,
    ) -> Result<IndexMap<String, Value>, ConfluidError> {
        let mut out = IndexMap::new();
        if !args_str.trim().is_empty() {
            for fragment in args_str.split(',') {
                if !fragment.contains('=') {
                    return Err(ConfluidError::config(
                        format!(
                            "malformed inline kwargs ({args_str:?}) at {}: fragment {:?} has no '='. Inline values cannot contain ',' — write lists/dicts (and any spaced values) in the block body instead: one `key: value` line per kwarg",
                            loc.format_short(),
                            fragment.trim()
                        ),
                        Some(loc),
                    ));
                }
            }
            for (k, v) in split_inline_pairs(args_str) {
                out.insert(k, parse_value(&v));
            }
        }
        Ok(out)
    }

    fn compose_tagged(&mut self, full_tag: &str, node: &YamlAst) -> Result<Value, ConfluidError> {
        let loc = node.loc().clone();
        if full_tag == "!clone" || full_tag.starts_with("!clone:") {
            return Err(ConfluidError::config(
                "!clone: was removed — independence has one spelling: write the marker again. To SHARE one instance use !ref: / ${ref:...}",
                Some(&loc),
            ));
        }

        if full_tag == "!ref" {
            let YamlAst::Scalar { text, .. } = node else {
                return Err(ConfluidError::config(
                    "!ref expects a scalar target path",
                    Some(&loc),
                ));
            };
            return Ok(Value::Reference(ReferenceMarker {
                path: text.trim().to_string(),
                kwargs: IndexMap::new(),
                yaml_loc: Some(loc),
            }));
        }

        if let Some(suffix) = full_tag.strip_prefix("!ref:") {
            if suffix.trim().is_empty() {
                return Err(ConfluidError::config(
                    "!ref: needs a non-empty target path",
                    Some(&loc),
                ));
            }
            let mut ref_m = ReferenceMarker {
                path: suffix.trim().to_string(),
                kwargs: IndexMap::new(),
                yaml_loc: Some(loc.clone()),
            };
            if let YamlAst::Map { entries, .. } = node {
                self.refuse_malformed_keys(entries)?;
                let mut seen_m = BTreeSet::new();
                let vm = self.construct_merged_entries(entries, &mut seen_m)?;
                ref_m.kwargs = crate::merger::value_map_to_string_map(vm);
            }
            return Ok(Value::Reference(ref_m));
        }

        if full_tag == "!class" {
            let YamlAst::Scalar { text, .. } = node else {
                return Err(ConfluidError::config(
                    "!class expects a scalar target",
                    Some(&loc),
                ));
            };
            let call_re = Regex::new(r"^([\w.@=/,~$-]+)\((.*)\)$").expect("valid call regex");
            let mut marker = if let Some(caps) = call_re.captures(text) {
                let name = caps.get(1).map_or("", |m| m.as_str());
                let inline =
                    self.parse_inline_kwargs(caps.get(2).map_or("", |m| m.as_str()), &loc)?;
                let mut m = TargetMarker::new_target(name);
                m.kwargs = inline;
                m
            } else {
                TargetMarker::new_target(text.trim())
            };
            marker.yaml_loc = Some(loc);
            return Ok(Value::Target(Arc::new(RwLock::new(marker))));
        }

        if let Some((prefix, is_partial)) = full_tag
            .strip_prefix("!class:")
            .map(|s| (("!class:", s), false))
            .or_else(|| {
                full_tag
                    .strip_prefix("!partial:")
                    .map(|s| (("!partial:", s), true))
            })
            .or_else(|| {
                full_tag
                    .strip_prefix("!lazy:")
                    .map(|s| (("!partial:", s), true))
            })
        {
            let (label, tag_suffix) = prefix;
            if tag_suffix.trim().is_empty() {
                return Err(ConfluidError::config(
                    format!("{label} needs a target class/callable name"),
                    Some(&loc),
                ));
            }
            let call_re = Regex::new(r"^([\w.@=/,~$-]+)\((.*)\)$").expect("valid call regex");
            let caps_opt = call_re.captures(tag_suffix);
            if tag_suffix.contains('(') && caps_opt.is_none() {
                let head = tag_suffix.split('(').next().unwrap_or(tag_suffix);
                return Err(ConfluidError::config(
                    format!(
                        "{label}{tag_suffix} at {} carries malformed inline kwargs — a tag cannot contain spaces (YAML ends it at the first one) and the parens must close. Write `{label}{head}(a=1,b=2)` without spaces, or use the block body",
                        loc.format_short()
                    ),
                    Some(&loc),
                ));
            }
            if matches!(node, YamlAst::Seq { .. }) {
                return Err(ConfluidError::config(
                    format!(
                        "{label}{tag_suffix} at {} has a SEQUENCE body — a marker's body is its kwargs mapping, and a sequence has no keys. Put the list under a named kwarg (`items:` with the list below), or drop the tag if a plain list was meant",
                        loc.format_short()
                    ),
                    Some(&loc),
                ));
            }
            if let YamlAst::Scalar { text, .. } = node {
                if !text.trim().is_empty() {
                    return Err(ConfluidError::config(
                        format!(
                            "{label}{tag_suffix} at {} is followed by the scalar {text:?}, which a marker cannot carry — kwargs are a mapping body (`key: value` lines) or inline `(k=v)` on the tag",
                            loc.format_short()
                        ),
                        Some(&loc),
                    ));
                }
            }

            let (name, mut kwargs) = if let Some(caps) = caps_opt {
                let n = caps.get(1).map_or("", |m| m.as_str()).to_string();
                let inl = self.parse_inline_kwargs(caps.get(2).map_or("", |m| m.as_str()), &loc)?;
                (n, inl)
            } else {
                (tag_suffix.to_string(), IndexMap::new())
            };

            if let YamlAst::Map { entries, .. } = node {
                self.refuse_malformed_keys(entries)?;
                let mut seen_m = BTreeSet::new();
                let vm = self.construct_merged_entries(entries, &mut seen_m)?;
                let body_map = crate::merger::value_map_to_string_map(vm);
                let mut conflicting: Vec<&str> = body_map
                    .keys()
                    .map(String::as_str)
                    .filter(|k| RESERVED_KEYS.contains(k))
                    .collect();
                if !conflicting.is_empty() {
                    conflicting.sort_unstable();
                    return Err(ConfluidError::config(
                        format!(
                            "{label}{tag_suffix} at {} carries the reserved key(s) {conflicting:?} in its body — the tag already declares the marker, so the mixed node is one spelling too many (the key would silently become a constructor kwarg). Use ONE spelling: the tag alone, or a reserved-key mapping alone",
                            loc.format_short()
                        ),
                        Some(&loc),
                    ));
                }
                for (bk, bv) in body_map {
                    kwargs.insert(bk, bv);
                }
            }

            let mut marker = if is_partial {
                TargetMarker::new_partial(name)
            } else {
                TargetMarker::new_target(name)
            };
            marker.kwargs = kwargs;
            marker.yaml_loc = Some(loc);
            return Ok(Value::Target(Arc::new(RwLock::new(marker))));
        }

        if let Some((tag_suffix, negate)) = full_tag
            .strip_prefix("!scope:")
            .map(|s| (s, false))
            .or_else(|| full_tag.strip_prefix("!notscope:").map(|s| (s, true)))
        {
            if tag_suffix.trim().is_empty() {
                return Err(ConfluidError::config(
                    format!(
                        "!scope:/!notscope: at {} names no dimension — write `!scope:debug` or `!scope:framework=torch`",
                        loc.format_short()
                    ),
                    Some(&loc),
                ));
            }
            let (key, val) = parse_scope_arg(tag_suffix, Some(&loc))?;
            let contents = match node {
                YamlAst::Map { entries, .. } => {
                    self.refuse_malformed_keys(entries)?;
                    let mut seen_m = BTreeSet::new();
                    Value::Map(self.construct_merged_entries(entries, &mut seen_m)?)
                }
                YamlAst::Seq { items, .. } => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        out.push(self.compose(item)?);
                    }
                    Value::Seq(out)
                }
                YamlAst::Scalar { text, .. } => {
                    if text.is_empty() {
                        Value::Map(ValueMap::new())
                    } else {
                        parse_value(text)
                    }
                }
                YamlAst::Alias { .. } => unreachable!(),
            };
            let mut dims = IndexMap::new();
            dims.insert(key, val);
            return Ok(Value::Scope(ScopeBlock {
                dims,
                negate,
                contents: Box::new(contents),
                yaml_loc: Some(loc),
            }));
        }

        // Standard YAML 1.1/1.2 core tags (`!!str`, `!!int`, `!!float`, `!!bool`, `!!null`, `!!seq`, `!!map`)
        match full_tag {
            "!!str" | "tag:yaml.org,2002:str" => {
                if let YamlAst::Scalar { text, .. } = node {
                    return Ok(Value::Str(text.clone()));
                }
            }
            "!!int" | "tag:yaml.org,2002:int" => {
                if let YamlAst::Scalar { text, .. } = node {
                    return text.parse::<i64>().map(Value::Int).map_err(|_| {
                        ConfluidError::config(format!("invalid !!int {text:?}"), Some(&loc))
                    });
                }
            }
            "!!float" | "tag:yaml.org,2002:float" => {
                if let YamlAst::Scalar { text, .. } = node {
                    return text.parse::<f64>().map(Value::Float).map_err(|_| {
                        ConfluidError::config(format!("invalid !!float {text:?}"), Some(&loc))
                    });
                }
            }
            "!!bool" | "tag:yaml.org,2002:bool" => {
                if let YamlAst::Scalar { text, .. } = node {
                    return match parse_yaml11_plain_scalar(text) {
                        Value::Bool(b) => Ok(Value::Bool(b)),
                        _ => Err(ConfluidError::config(
                            format!("invalid !!bool {text:?}"),
                            Some(&loc),
                        )),
                    };
                }
            }
            "!!null" | "tag:yaml.org,2002:null" => return Ok(Value::Null),
            _ => {}
        }

        Err(ConfluidError::config(
            format!("unknown YAML tag {full_tag:?}"),
            Some(&loc),
        ))
    }

    fn compose(&mut self, node: &YamlAst) -> Result<Value, ConfluidError> {
        if let YamlAst::Alias { anchor_id, loc } = node {
            if let Some(built) = self.built_anchors.get(anchor_id) {
                return Ok(built.clone());
            }
            let target_ast = self
                .anchors
                .get(anchor_id)
                .ok_or_else(|| {
                    ConfluidError::config(format!("unknown YAML alias id {anchor_id}"), Some(loc))
                })?
                .clone();
            let val = self.compose(&target_ast)?;
            self.built_anchors.insert(*anchor_id, val.clone());
            return Ok(val);
        }

        let aid = node.anchor_id();
        if aid > 0 {
            if let Some(built) = self.built_anchors.get(&aid) {
                return Ok(built.clone());
            }
        }

        let val = if let Some(tag) = node.tag_str() {
            if !self.allow_confluid_tags && tag.starts_with('!') && !tag.starts_with("!!") {
                return Err(ConfluidError::config(
                    format!("custom tag {tag:?} is not allowed in plain YAML parsing"),
                    Some(node.loc()),
                ));
            }
            self.compose_tagged(tag, node)?
        } else {
            match node {
                YamlAst::Scalar { text, style, .. } => {
                    if *style == ScalarStyle::Plain {
                        parse_yaml11_plain_scalar(text)
                    } else {
                        Value::Str(text.clone())
                    }
                }
                YamlAst::Seq { items, loc, .. } => {
                    // Check if the first item is a `_scope_` / `_notscope_` mapping!
                    let first_real = if let Some(first) = items.first() {
                        Some(self.deref_ast(first)?)
                    } else {
                        None
                    };
                    let marks_scope = self.allow_confluid_tags
                        && match first_real {
                            Some(YamlAst::Map { tag: None, .. }) => {
                                let mut seen = BTreeSet::new();
                                let knames = self.node_key_names(first_real.unwrap(), &mut seen)?;
                                knames.contains(SCOPE_KEY) || knames.contains(NOTSCOPE_KEY)
                            }
                            _ => false,
                        };
                    let mut composed_items = Vec::with_capacity(items.len());
                    for item in items {
                        composed_items.push(self.compose(item)?);
                    }
                    if marks_scope {
                        if let Some(Value::Scope(first_sb)) = composed_items.first().cloned() {
                            if let Value::Map(ref cond_body) = *first_sb.contents {
                                if !cond_body.is_empty() {
                                    let keys_str: Vec<String> = cond_body
                                        .keys()
                                        .map(|k| format!("{:?}", k.to_key_string()))
                                        .collect();
                                    let first_loc = items[0].loc();
                                    return Err(ConfluidError::config(
                                        format!(
                                            "a conditional list block's first item is its condition and carries only {SCOPE_KEY}/{NOTSCOPE_KEY} — {} at {} would be dropped. Write it as its own item of the block's body, after the condition.",
                                            keys_str.join(", "),
                                            first_loc.format_short()
                                        ),
                                        Some(first_loc),
                                    ));
                                }
                            }
                            // P4b: fresh ScopeBlock per sequence so anchored `*cond` keeps each list's body!
                            let tail = composed_items.into_iter().skip(1).collect();
                            Value::Scope(ScopeBlock {
                                dims: first_sb.dims,
                                negate: first_sb.negate,
                                contents: Box::new(Value::Seq(tail)),
                                yaml_loc: Some(loc.clone()),
                            })
                        } else {
                            Value::Seq(composed_items)
                        }
                    } else {
                        Value::Seq(composed_items)
                    }
                }
                YamlAst::Map { entries, loc, .. } => {
                    self.refuse_malformed_keys(entries)?;
                    let mut seen_k = BTreeSet::new();
                    let key_names = self.node_key_names(node, &mut seen_k)?;
                    let has_reserved = self.allow_confluid_tags
                        && RESERVED_KEYS.iter().any(|rk| key_names.contains(*rk));
                    let mut seen_m = BTreeSet::new();
                    let map = self.construct_merged_entries(entries, &mut seen_m)?;
                    if has_reserved {
                        self.reserved_to_marker(map, loc)?
                    } else {
                        Value::Map(map)
                    }
                }
                YamlAst::Alias { .. } => unreachable!(),
            }
        };

        if aid > 0 {
            self.built_anchors.insert(aid, val.clone());
        }
        Ok(val)
    }
}

/// Parse a YAML string using Confluid's dual-spelling composer (`file` attaches `YamlLoc`s).
pub fn parse_confluid_yaml(text: &str, file: Option<String>) -> Result<Value, ConfluidError> {
    let (Some(ast), anchors) = parse_yaml_events_to_ast(text, file)? else {
        return Ok(Value::empty_map());
    };
    let mut composer = Composer {
        anchors: &anchors,
        built_anchors: HashMap::new(),
        allow_confluid_tags: true,
    };
    let out = composer.compose(&ast)?;
    if matches!(out, Value::Null) {
        Ok(Value::empty_map())
    } else {
        Ok(out)
    }
}

// ===========================================================================
// Passes 2–3: `import:`, `include:`, deferred scope includes, and `load`
// ===========================================================================

fn process_imports(data: &mut Value) -> Result<(), ConfluidError> {
    if let Value::Map(ref mut m) = data {
        if let Some(imports_val) = m.remove_str("import") {
            let names: Vec<String> = match imports_val {
                Value::Null => Vec::new(),
                Value::Str(s) => vec![s],
                Value::Seq(items) => {
                    let mut v = Vec::with_capacity(items.len());
                    for item in items {
                        let Value::Str(s) = item else {
                            return Err(ConfluidError::config(
                                "import: takes a module name or a list of names",
                                None,
                            ));
                        };
                        v.push(s);
                    }
                    v
                }
                other => {
                    return Err(ConfluidError::config(
                        format!(
                            "import: takes a module name or a list of names, got {}",
                            other.short_display()
                        ),
                        None,
                    ));
                }
            };
            IMPORT_ACCUMULATOR.with(|cell| {
                if let Some(ref mut acc) = *cell.borrow_mut() {
                    for name in &names {
                        if !acc.contains(name) {
                            acc.push(name.clone());
                        }
                    }
                }
            });
        }
    }
    match data {
        Value::Map(m) => {
            for v in m.values_mut() {
                process_imports(v)?;
            }
        }
        Value::Seq(items) => {
            for item in items.iter_mut() {
                process_imports(item)?;
            }
        }
        Value::Target(t) => {
            let mut kw = t.read().unwrap_or_else(|e| e.into_inner()).kwargs.clone();
            for v in kw.values_mut() {
                process_imports(v)?;
            }
            t.write().unwrap_or_else(|e| e.into_inner()).kwargs = kw;
        }
        _ => {}
    }
    Ok(())
}

fn anchor_include_entry(entry: &Value, current_path: &Path) -> Value {
    let Value::Str(ref s) = entry else {
        return entry.clone();
    };
    if s.trim().is_empty() || is_package_reference(s) {
        return entry.clone();
    }
    if let Ok(found) = resolve_config_path(s, current_path.parent()) {
        if path_exists(&found) {
            return Value::Str(found.to_string_lossy().into_owned());
        }
    }
    entry.clone()
}

fn anchor_deferred_include(contents: &mut ValueMap, current_path: &Path) {
    // Each include: the block writes.
    for (key, entries) in contents.iter_mut() {
        if !key.as_str().is_some_and(is_include_key) {
            continue;
        }
        match entries {
            Value::Str(_) => *entries = anchor_include_entry(entries, current_path),
            Value::Seq(items) => {
                for e in items.iter_mut() {
                    *e = anchor_include_entry(e, current_path);
                }
            }
            _ => {}
        }
    }
}

fn load_config_file(
    requested_str: &str,
    included_chain: &IndexMap<PathBuf, ()>,
    including: Option<&Path>,
) -> Result<Value, ConfluidError> {
    let base_dir = including.and_then(Path::parent);
    let resolved = resolve_config_path(requested_str, base_dir).map_err(|err| {
        if let Some(inc) = including {
            if is_package_reference(requested_str) {
                return match err {
                    ConfluidError::ConfigFileNotFound { message, loc } => {
                        ConfluidError::file_not_found(
                            format!("{} includes {message}", inc.display()),
                            loc.as_ref(),
                        )
                    }
                    ConfluidError::Configuration { message, loc } => ConfluidError::config(
                        format!("{} includes {message}", inc.display()),
                        loc.as_ref(),
                    ),
                    other => other,
                };
            }
        }
        err
    })?;
    let canon_path = normalize_abs_path(&resolved);

    if included_chain.contains_key(&canon_path) {
        let mut chain: Vec<String> = included_chain
            .keys()
            .map(|p| p.display().to_string())
            .collect();
        chain.push(canon_path.display().to_string());
        return Err(ConfluidError::circular_include(
            format!("Circular include: {}", chain.join(" -> ")),
            None,
        ));
    }

    let mut next_chain = included_chain.clone();
    next_chain.insert(canon_path.clone(), ());
    record_loaded_path(&canon_path);

    if let Some(held) = held_text_for(&canon_path) {
        let mut parsed = parse_confluid_yaml(&held, Some(canon_path.display().to_string()))?;
        return import_and_include(&mut parsed, &canon_path, &next_chain);
    }

    if canon_path.is_dir() {
        let via = including
            .map(|p| format!("{} includes {requested_str}: ", p.display()))
            .unwrap_or_default();
        return Err(ConfluidError::file_not_found(
            format!(
                "{via}{} is a directory, not a config file",
                canon_path.display()
            ),
            None,
        ));
    }

    if !canon_path.exists() {
        let via = including
            .map(|p| format!("{} includes {requested_str}: ", p.display()))
            .unwrap_or_default();
        let req_path = expand_tilde(Path::new(requested_str));
        if req_path.is_absolute() {
            return Err(ConfluidError::file_not_found(
                format!("{via}Not found: {}", canon_path.display()),
                None,
            ));
        }
        let searched: Vec<String> = search_candidates(&req_path, base_dir)
            .into_iter()
            .map(|c| c.display().to_string())
            .collect();
        return Err(ConfluidError::file_not_found(
            format!(
                "{via}Not found: {requested_str} (searched: {})",
                searched.join(", ")
            ),
            None,
        ));
    }

    let raw_bytes = fs::read(&canon_path).map_err(|e| {
        ConfluidError::file_not_found(format!("{}: {e}", canon_path.display()), None)
    })?;
    let text = String::from_utf8(raw_bytes).map_err(|e| {
        ConfluidError::config(
            format!(
                "{}: not a UTF-8 text file (invalid UTF-8 at byte {})",
                canon_path.display(),
                e.utf8_error().valid_up_to()
            ),
            None,
        )
    })?;

    let mut parsed = parse_confluid_yaml(&text, Some(canon_path.display().to_string()))?;
    import_and_include(&mut parsed, &canon_path, &next_chain)
}

/// The documents one `include:` names, loaded in the order it lists them.
fn included_documents(
    inc_val: Value,
    current_path: &Path,
    included_chain: &IndexMap<PathBuf, ()>,
    spliced: &mut Vec<PathBuf>,
) -> Result<Vec<ValueMap>, ConfluidError> {
    let inc_list: Vec<String> = match inc_val {
        Value::Str(s) => vec![s],
        Value::Seq(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Value::Str(s) = item else {
                    return Err(ConfluidError::config(
                        format!(
                            "include: entries must be paths, got {} (in {})",
                            item.short_display(),
                            current_path.display()
                        ),
                        None,
                    ));
                };
                out.push(s);
            }
            out
        }
        other => {
            return Err(ConfluidError::config(
                format!(
                    "include: takes a path or a list of paths, got {} (in {})",
                    other.short_display(),
                    current_path.display()
                ),
                None,
            ));
        }
    };

    let mut included_maps = Vec::with_capacity(inc_list.len());
    for inc_path in &inc_list {
        if inc_path.trim().is_empty() {
            return Err(ConfluidError::config(
                format!(
                    "include: takes a non-empty path (in {})",
                    current_path.display()
                ),
                None,
            ));
        }
        let loaded = load_config_file(inc_path, included_chain, Some(current_path))?;
        let Value::Map(m) = loaded else {
            return Err(ConfluidError::config(
                format!(
                    "included file {inc_path:?} must evaluate to a mapping (in {})",
                    current_path.display()
                ),
                None,
            ));
        };
        spliced.push(PathBuf::from(inc_path));
        included_maps.push(m);
    }
    Ok(included_maps)
}

/// Paste each `include:` of `block` where it stands and fold the segments with `deep_merge`.
///
/// A mapping may write `include:` more than once ([`number_repeated_includes`]): each is pasted at its own line, so
/// a base included first and a file included last both take the place they were written in.
fn splice_includes(
    block: ValueMap,
    current_path: &Path,
    included_chain: &IndexMap<PathBuf, ()>,
    spliced: &mut Vec<PathBuf>,
) -> Result<ValueMap, ConfluidError> {
    let mut segments: Vec<ValueMap> = Vec::new();
    let mut current_seg = ValueMap::new();
    for (k, v) in block {
        // Each include: of the mapping, the first and every repeat, at its own line.
        if k.as_str().is_some_and(is_include_key) {
            if !current_seg.is_empty() {
                segments.push(current_seg);
                current_seg = ValueMap::new();
            }
            // Pasted here, in order.
            segments.extend(included_documents(
                v,
                current_path,
                included_chain,
                spliced,
            )?);
        } else {
            current_seg.insert(k, v);
        }
    }
    if !current_seg.is_empty() {
        segments.push(current_seg);
    }

    let mut merged = ValueMap::new();
    for seg in &segments {
        merged = deep_merge(&merged, seg);
    }
    Ok(merged)
}

fn process_includes_recursive(
    data: &Value,
    current_path: &Path,
    included_chain: &IndexMap<PathBuf, ()>,
    spliced: &mut Vec<PathBuf>,
) -> Result<Value, ConfluidError> {
    match data {
        Value::Seq(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(process_includes_recursive(
                    item,
                    current_path,
                    included_chain,
                    spliced,
                )?);
            }
            Ok(Value::Seq(out))
        }
        Value::Target(target_arc) => {
            let cur_vm = {
                let g = target_arc.read().unwrap_or_else(|e| e.into_inner());
                crate::merger::string_map_to_value_map(&g.kwargs)
            };
            let next_val = process_includes_recursive(
                &Value::Map(cur_vm),
                current_path,
                included_chain,
                spliced,
            )?;
            if let Value::Map(next_vm) = next_val {
                target_arc.write().unwrap_or_else(|e| e.into_inner()).kwargs =
                    crate::merger::value_map_to_string_map(next_vm);
            }
            Ok(Value::Target(target_arc.clone()))
        }
        Value::Scope(sb) => {
            let next_contents = match &*sb.contents {
                Value::Map(m) => {
                    let mut pm = ValueMap::with_capacity(m.len());
                    for (k, v) in m {
                        pm.insert(
                            k.clone(),
                            process_includes_recursive(v, current_path, included_chain, spliced)?,
                        );
                    }
                    anchor_deferred_include(&mut pm, current_path);
                    Value::Map(pm)
                }
                other => process_includes_recursive(other, current_path, included_chain, spliced)?,
            };
            Ok(Value::Scope(ScopeBlock {
                dims: sb.dims.clone(),
                negate: sb.negate,
                contents: Box::new(next_contents),
                yaml_loc: sb.yaml_loc.clone(),
            }))
        }
        Value::Map(m) => {
            let mut pm = ValueMap::with_capacity(m.len());
            for (k, v) in m {
                pm.insert(
                    k.clone(),
                    process_includes_recursive(v, current_path, included_chain, spliced)?,
                );
            }
            if pm.keys().any(|k| k.as_str().is_some_and(is_include_key)) {
                pm = splice_includes(pm, current_path, included_chain, spliced)?;
            }
            Ok(Value::Map(pm))
        }
        other => Ok(other.clone()),
    }
}

fn import_and_include(
    data: &mut Value,
    base_path: &Path,
    included_chain: &IndexMap<PathBuf, ()>,
) -> Result<Value, ConfluidError> {
    if matches!(data, Value::Map(_)) {
        process_imports(data)?;
    }
    let mut spliced = Vec::new();
    process_includes_recursive(data, base_path, included_chain, &mut spliced)
}

fn settle_scopes_and_includes(
    mut data: Value,
    base_path: &Path,
    active: &IndexMap<String, Option<String>>,
    requested: &[String],
    aliases: &IndexMap<String, Vec<String>>,
    source: Option<&str>,
) -> Result<Value, ConfluidError> {
    let mut bare = Vec::new();
    for raw in requested {
        if parse_scope_arg(raw, None)?.1.is_none() {
            bare.push(raw.clone());
        }
    }
    let mut declared = DeclaredScopes::default();
    for _ in 0..MAX_SETTLE_PASSES {
        if !bare.is_empty() {
            declared.add(&data);
        }
        data = resolve_scopes(&data, active)?;
        let mut spliced = Vec::new();
        data = process_includes_recursive(&data, base_path, &IndexMap::new(), &mut spliced)?;
        if spliced.is_empty() {
            refuse_undeclared_bare_scopes(&bare, &declared, aliases, source)?;
            return Ok(data);
        }
    }
    Err(ConfluidError::config(
        format!(
            "include: directives inside scope blocks did not settle after {MAX_SETTLE_PASSES} passes (starting from {}) — two files including each other from inside a scope block expose one another's directive on every pass",
            base_path.display()
        ),
        None,
    ))
}

fn resolve_held_texts(
    raw: &HashMap<PathBuf, String>,
) -> Result<HashMap<PathBuf, String>, ConfluidError> {
    let mut held = HashMap::with_capacity(raw.len());
    let mut spelled: HashMap<PathBuf, PathBuf> = HashMap::new();
    for (k, text) in raw {
        let norm = normalize_abs_path(k);
        if let Some(prev) = held.get(&norm) {
            if prev != text {
                return Err(ConfluidError::config(
                    format!(
                        "load(texts=...): two different texts for {} — the keys {} and {} name the same file. Pass one.",
                        norm.display(),
                        spelled[&norm].display(),
                        k.display()
                    ),
                    None,
                ));
            }
        }
        held.insert(norm.clone(), text.clone());
        spelled.entry(norm).or_insert_with(|| k.clone());
    }
    Ok(held)
}

fn load_inner(input: LoadInput, opts: &LoadOptions) -> Result<Value, ConfluidError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut base_path = cwd.join("string.yaml");
    let mut source_name: Option<String> = None;
    let mut ctx_opt = opts.context.clone();

    // ---- Passes 1–3: parse, import, include -----------------------------------
    let mut data = match input {
        LoadInput::Path(p) => {
            let p_str = p.to_string_lossy().into_owned();
            let resolved = resolve_config_path(&p_str, None)?;
            base_path = resolved.clone();
            source_name = Some(resolved.display().to_string());
            load_config_file(&p_str, &IndexMap::new(), None)?
        }
        LoadInput::TextOrPath(s) => {
            if names_a_file(&s) {
                let resolved = resolve_config_path(&s, None)?;
                base_path = resolved.clone();
                source_name = Some(resolved.display().to_string());
                load_config_file(&s, &IndexMap::new(), None)?
            } else {
                let mut parsed = parse_confluid_yaml(&s, None)?;
                import_and_include(&mut parsed, &base_path, &IndexMap::new())?
            }
        }
        LoadInput::Data(val) => {
            let mut copy_memo = HashMap::new();
            let mut copied = document_copy(&val, &mut copy_memo);
            if let Some(ref c) = ctx_opt {
                ctx_opt = Some(document_copy(c, &mut copy_memo));
            }
            import_and_include(&mut copied, &base_path, &IndexMap::new())?
        }
    };

    if opts.until == Stage::Raw {
        return Ok(data);
    }

    // ---- Pass 4: scopes alternating with deferred includes --------------------
    if matches!(data, Value::Map(_)) {
        let aliases = extract_scope_aliases(&data, None)?;
        let defaults = parse_default_scopes(
            data.as_map().and_then(|m| m.get_str("default_scopes")),
            None,
        )?;
        let active = normalize_active(&opts.scopes, &aliases, &defaults)?;
        data = settle_scopes_and_includes(
            data,
            &base_path,
            &active,
            &opts.scopes,
            &aliases,
            source_name.as_deref(),
        )?;
    } else if !opts.scopes.is_empty() {
        let empty_a = IndexMap::new();
        let empty_d = IndexMap::new();
        let active = normalize_active(&opts.scopes, &empty_a, &empty_d)?;
        data = settle_scopes_and_includes(
            data,
            &base_path,
            &active,
            &opts.scopes,
            &empty_a,
            source_name.as_deref(),
        )?;
    }

    // ---- Passes 5–6: dotted expansion + single-pass interpolation -------------
    if matches!(data, Value::Map(_)) {
        process_imports(&mut data)?;
    }
    hoist_marker_placeholders(&mut data)?;
    if let Value::Map(ref m) = data {
        let mut expanded = expand_dotted_keys(m)?;
        fold_reference_kwargs(&mut expanded)?;
        data = Value::Map(expanded);
    }
    if let Some(mut c) = ctx_opt.take() {
        hoist_marker_placeholders(&mut c)?;
        if let Value::Map(ref cm) = c {
            c = Value::Map(expand_dotted_keys(cm)?);
        }
        ctx_opt = Some(c);
    }

    let interp_ctx = ctx_opt
        .clone()
        .or_else(|| matches!(data, Value::Map(_)).then(|| data.clone()))
        .unwrap_or_else(Value::empty_map);
    let mut resolver = Resolver::new(interp_ctx);
    data = resolver.resolve(&data, None)?;
    if let Some(c) = ctx_opt.take() {
        ctx_opt = Some(resolver.resolve(&c, None)?);
    }

    if opts.until == Stage::Document {
        return Ok(data);
    }

    // ---- Passes 7–9: settle, instantiate, solidify ----------------------------
    let engine_ctx = ctx_opt
        .as_ref()
        .or_else(|| matches!(data, Value::Map(_)).then_some(&data));
    if opts.until == Stage::Settled {
        return settle(&data, engine_ctx);
    }
    materialize(&data, engine_ctx, opts.solidify)
}

/// Load a configuration (file path, `pkg://` reference, YAML text, or parsed `Value`) with
/// explicit [`LoadOptions`].
pub fn load_with(input: impl Into<LoadInput>, opts: &LoadOptions) -> Result<Value, ConfluidError> {
    let held_guard_val = match &opts.texts {
        Some(t) => Some(resolve_held_texts(t)?),
        None => None,
    };
    let prev_held = HELD_TEXTS.with(|c| {
        if let Some(h) = held_guard_val {
            c.replace(Some(h))
        } else {
            c.borrow().clone()
        }
    });
    let had_texts = opts.texts.is_some();
    struct HeldGuard {
        active: bool,
        prev: Option<HashMap<PathBuf, String>>,
    }
    impl Drop for HeldGuard {
        fn drop(&mut self) {
            if self.active {
                HELD_TEXTS.with(|c| {
                    *c.borrow_mut() = self.prev.take();
                });
            }
        }
    }
    let _hg = HeldGuard {
        active: had_texts,
        prev: prev_held,
    };
    load_inner(input.into(), opts)
}

/// Load a configuration up to `opts.until` and also return the deduplicated list of every file
/// read (`return_paths = true` parity).
pub fn load_with_paths(
    input: impl Into<LoadInput>,
    opts: &LoadOptions,
) -> Result<(Value, Vec<PathBuf>), ConfluidError> {
    let prev_inc = INCLUDE_ACCUMULATOR.with(|c| c.replace(Some(Vec::new())));
    struct IncGuard(Option<Vec<PathBuf>>);
    impl Drop for IncGuard {
        fn drop(&mut self) {
            INCLUDE_ACCUMULATOR.with(|c| {
                *c.borrow_mut() = self.0.take();
            });
        }
    }
    let res = load_with(input, opts);
    let raw_paths = INCLUDE_ACCUMULATOR
        .with(|c| c.borrow().clone())
        .unwrap_or_default();
    let _ig = IncGuard(prev_inc);
    let val = res?;

    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for p in raw_paths {
        if seen.insert(p.clone()) {
            ordered.push(p);
        }
    }
    Ok((val, ordered))
}

/// Load a configuration with default options (`Stage::Objects`, `solidify = true`) — the ONE door.
pub fn load(input: impl Into<LoadInput>) -> Result<Value, ConfluidError> {
    load_with(input, &LoadOptions::default())
}

/// Load a configuration and convert the root result directly into typed Rust `T`.
pub fn load_as<T: crate::traits::ConfluidValue>(
    input: impl Into<LoadInput>,
) -> Result<T, ConfluidError> {
    load(input)?.into_typed::<T>()
}
