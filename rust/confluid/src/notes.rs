//! Static config-file documentation reader (`document_notes`, §35): extracts top-level setting
//! comments, nested plain-mapping comments, `!ref:`/`_ref_` parameter feeds, and scope notes
//! directly from YAML source text without constructing or importing anything.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use saphyr_parser::{Event, Parser, Span};

use crate::error::ConfluidError;
use crate::keys::{NOTSCOPE_KEY, PARTIAL_KEY, REF_KEY, SCOPE_KEY, TARGET_KEY};
use crate::loader::resolve_config_path;
use crate::scopes::METADATA_KEYS;

const CLASS_TAGS: &[&str] = &["!class:", "!partial:", "!lazy:"];

/// One documented setting in a YAML config file (§35).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyNote {
    /// Key name as written.
    pub name: String,
    /// 1-based line number in the file.
    pub line: usize,
    /// Extracted comment (lines directly above, or end-of-line + aligned continuation comments).
    pub comment: String,
    /// `(class_name, parameter_name)` pairs fed via `!ref:<name>` / `_ref_: <name>`.
    pub feeds: Vec<(String, String)>,
    /// Nested key notes when the setting's value is a plain mapping.
    pub children: Vec<KeyNote>,
}

/// One documented scope block in a YAML config file (§35).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeNote {
    /// `--scope` activation string (`"quick"`, `"task=classification"`, `"a=1,b=2"`).
    pub activation: String,
    /// `true` for `!notscope:` / `_notscope_`.
    pub negated: bool,
    /// 1-based line number in the file.
    pub line: usize,
    /// Extracted comment on the holding key or list item.
    pub comment: String,
}

/// Top-level settings and scope blocks extracted from a single YAML file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentNotes {
    /// Top-level settings in file order.
    pub keys: Vec<KeyNote>,
    /// Scope blocks in file order.
    pub scopes: Vec<ScopeNote>,
}

#[derive(Debug, Clone)]
enum NoteAst {
    Scalar {
        text: String,
        tag: Option<String>,
        start_line: usize,
        end_col: usize,
    },
    Seq {
        items: Vec<NoteAst>,
        tag: Option<String>,
        start_line: usize,
        end_col: usize,
    },
    Map {
        entries: Vec<(NoteAst, NoteAst)>,
        tag: Option<String>,
        start_line: usize,
        end_col: usize,
    },
}

impl NoteAst {
    fn start_line(&self) -> usize {
        match self {
            Self::Scalar { start_line, .. }
            | Self::Seq { start_line, .. }
            | Self::Map { start_line, .. } => *start_line,
        }
    }

    fn end_col(&self) -> usize {
        match self {
            Self::Scalar { end_col, .. }
            | Self::Seq { end_col, .. }
            | Self::Map { end_col, .. } => *end_col,
        }
    }

    fn tag_str(&self) -> Option<&str> {
        match self {
            Self::Scalar { tag, .. } | Self::Seq { tag, .. } | Self::Map { tag, .. } => {
                tag.as_deref()
            }
        }
    }
}

fn compose_note_ast(text: &str) -> Result<Option<NoteAst>, ConfluidError> {
    let mut parser = Parser::new_from_str(text).keep_tags(true);
    let mut events: Vec<(Event<'_>, Span)> = Vec::new();
    for ev in &mut parser {
        let pair =
            ev.map_err(|e| ConfluidError::config(format!("YAML syntax error: {e}"), None))?;
        events.push(pair);
    }
    let mut idx = 0usize;
    while idx < events.len() {
        match events[idx].0 {
            Event::StreamStart | Event::DocumentStart(_) => idx += 1,
            _ => break,
        }
    }
    if idx >= events.len() || matches!(events[idx].0, Event::DocumentEnd | Event::StreamEnd) {
        return Ok(None);
    }

    fn build(events: &[(Event<'_>, Span)], idx: &mut usize) -> NoteAst {
        let (ref ev, ref span) = events[*idx];
        let start_line = span.start.line().saturating_sub(1); // 0-based index into `lines`
        let end_col = span.end.col();
        *idx += 1;
        match ev {
            Event::Scalar(val, _, _, tag_opt) => NoteAst::Scalar {
                text: val.to_string(),
                tag: tag_opt
                    .as_ref()
                    .map(|t| format!("{}{}", t.handle, t.suffix)),
                start_line,
                end_col,
            },
            Event::Alias(_) => NoteAst::Scalar {
                text: String::new(),
                tag: None,
                start_line,
                end_col,
            },
            Event::SequenceStart(_, tag_opt) => {
                let tag = tag_opt
                    .as_ref()
                    .map(|t| format!("{}{}", t.handle, t.suffix));
                let mut items = Vec::new();
                while *idx < events.len() && !matches!(events[*idx].0, Event::SequenceEnd) {
                    items.push(build(events, idx));
                }
                let seq_end_col = if *idx < events.len() {
                    let c = events[*idx].1.end.col();
                    *idx += 1;
                    c
                } else {
                    end_col
                };
                NoteAst::Seq {
                    items,
                    tag,
                    start_line,
                    end_col: seq_end_col,
                }
            }
            Event::MappingStart(_, tag_opt) => {
                let tag = tag_opt
                    .as_ref()
                    .map(|t| format!("{}{}", t.handle, t.suffix));
                let mut entries = Vec::new();
                while *idx < events.len() && !matches!(events[*idx].0, Event::MappingEnd) {
                    let k = build(events, idx);
                    let v = build(events, idx);
                    entries.push((k, v));
                }
                let map_end_col = if *idx < events.len() {
                    let c = events[*idx].1.end.col();
                    *idx += 1;
                    c
                } else {
                    end_col
                };
                NoteAst::Map {
                    entries,
                    tag,
                    start_line,
                    end_col: map_end_col,
                }
            }
            _ => NoteAst::Scalar {
                text: String::new(),
                tag: None,
                start_line,
                end_col,
            },
        }
    }

    Ok(Some(build(&events, &mut idx)))
}

fn is_section_rule(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        let ch = bytes[i];
        if matches!(ch, b'-' | b'=' | b'*' | b'~' | b'_')
            && bytes[i + 1] == ch
            && bytes[i + 2] == ch
            && bytes[i + 3] == ch
        {
            return true;
        }
        i += 1;
    }
    false
}

fn comment_column(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        Some(line.len() - trimmed.len())
    } else {
        None
    }
}

fn comment_text(line: &str) -> String {
    line.trim_start().trim_start_matches('#').trim().to_string()
}

fn trailing_column(line: &str, start_col: usize) -> Option<usize> {
    let chars: Vec<char> = line.chars().collect();
    if start_col >= chars.len() {
        return None;
    }
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    for (col, &ch) in chars.iter().enumerate().skip(start_col) {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if (ch == '\'' || ch == '"') && matches!(prev, ' ' | '\t' | '[' | '{' | ',' | ':') {
            quote = Some(ch);
        } else if ch == '#' && matches!(prev, ' ' | '\t') {
            return Some(col);
        }
        prev = ch;
    }
    None
}

fn carried_on(lines: &[&str], index: usize, column: Option<usize>) -> Vec<String> {
    let Some(col) = column else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &row_line in &lines[index + 1..] {
        if comment_column(row_line) != Some(col) {
            break;
        }
        let text = comment_text(row_line);
        if is_section_rule(&text) {
            break;
        }
        out.push(text);
    }
    out
}

fn comment_of(lines: &[&str], node: &NoteAst) -> String {
    let index = node.start_line();
    let mut above: Vec<String> = Vec::new();
    let mut row = index as isize - 1;
    while row >= 0 {
        let r = row as usize;
        if comment_column(lines[r]).is_none() {
            break;
        }
        let text = comment_text(lines[r]);
        if is_section_rule(&text) {
            break;
        }
        above.push(text);
        row -= 1;
    }
    if !above.is_empty() && row >= 0 {
        let code_row = row as usize;
        if comment_column(lines[code_row]).is_none() {
            let carried = carried_on(lines, code_row, trailing_column(lines[code_row], 0)).len();
            let keep = above.len().saturating_sub(carried);
            above.truncate(keep);
        }
    }
    above.reverse();
    let joined_above: String = above
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !joined_above.is_empty() {
        return joined_above;
    }

    let line = lines.get(index).copied().unwrap_or("");
    let Some(col) = trailing_column(line, node.end_col()) else {
        return String::new();
    };
    let tail_first: String = line
        .chars()
        .skip(col + 1)
        .collect::<String>()
        .trim()
        .to_string();
    let mut parts = Vec::new();
    if !tail_first.is_empty() {
        parts.push(tail_first);
    }
    for c in carried_on(lines, index, Some(col)) {
        if !c.is_empty() {
            parts.push(c);
        }
    }
    parts.join(" ")
}

fn scope_of_ast(node: &NoteAst) -> Option<(String, bool)> {
    if let Some(tag) = node.tag_str() {
        if let Some(s) = tag.strip_prefix("!scope:") {
            return Some((s.to_string(), false));
        }
        if let Some(s) = tag.strip_prefix("!notscope:") {
            return Some((s.to_string(), true));
        }
    }
    if let NoteAst::Map { entries, .. } = node {
        for (k, v) in entries {
            if let NoteAst::Scalar { text, .. } = k {
                if text == SCOPE_KEY || text == NOTSCOPE_KEY {
                    let act = match v {
                        NoteAst::Map { entries: dims, .. } => dims
                            .iter()
                            .filter_map(|(dk, dv)| {
                                let NoteAst::Scalar { text: dname, .. } = dk else {
                                    return None;
                                };
                                match dv {
                                    NoteAst::Scalar { text: dval, .. }
                                        if !dval.is_empty() && dval != "~" && dval != "null" =>
                                    {
                                        Some(format!("{dname}={dval}"))
                                    }
                                    _ => Some(dname.clone()),
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(","),
                        NoteAst::Scalar { text: s, .. } => s.clone(),
                        _ => String::new(),
                    };
                    return Some((act, text == NOTSCOPE_KEY));
                }
            }
        }
    }
    None
}

fn class_of_ast(node: &NoteAst) -> Option<String> {
    if let Some(tag) = node.tag_str() {
        for p in CLASS_TAGS {
            if let Some(rest) = tag.strip_prefix(p) {
                return Some(rest.to_string());
            }
        }
    }
    if let NoteAst::Map { entries, .. } = node {
        for (k, v) in entries {
            if let (NoteAst::Scalar { text: kt, .. }, NoteAst::Scalar { text: vt, .. }) = (k, v) {
                if kt == TARGET_KEY {
                    return Some(vt.clone());
                }
            }
        }
    }
    None
}

fn ref_name_of_ast(node: &NoteAst) -> Option<String> {
    if let Some(tag) = node.tag_str() {
        if let Some(rest) = tag.strip_prefix("!ref:") {
            return Some(rest.to_string());
        }
        if tag == "!ref" {
            if let NoteAst::Scalar { text, .. } = node {
                return Some(text.clone());
            }
        }
    }
    if let NoteAst::Map { entries, .. } = node {
        for (k, v) in entries {
            if let (NoteAst::Scalar { text: kt, .. }, NoteAst::Scalar { text: vt, .. }) = (k, v) {
                if kt == REF_KEY {
                    return Some(vt.clone());
                }
            }
        }
    }
    None
}

fn collect_scopes_and_feeds(
    node: &NoteAst,
    holder: Option<&NoteAst>,
    lines: &[&str],
    scopes: &mut Vec<ScopeNote>,
    feeds: &mut HashMap<String, Vec<(String, String)>>,
) {
    if let Some((act, neg)) = scope_of_ast(node) {
        let at = holder.unwrap_or(node);
        scopes.push(ScopeNote {
            activation: act,
            negated: neg,
            line: at.start_line() + 1,
            comment: comment_of(lines, at),
        });
    }
    if let (Some(cls_name), NoteAst::Map { entries, .. }) = (class_of_ast(node), node) {
        for (k, v) in entries {
            if let (Some(rname), NoteAst::Scalar { text: param, .. }) = (ref_name_of_ast(v), k) {
                if param != TARGET_KEY && param != PARTIAL_KEY {
                    let head = rname.split('.').next().unwrap_or(&rname).to_string();
                    feeds
                        .entry(head.clone())
                        .or_default()
                        .push((cls_name.clone(), param.clone()));
                    if rname != head {
                        feeds
                            .entry(rname)
                            .or_default()
                            .push((cls_name.clone(), param.clone()));
                    }
                }
            }
        }
    }
    match node {
        NoteAst::Map { entries, .. } => {
            for (k, v) in entries {
                collect_scopes_and_feeds(v, Some(k), lines, scopes, feeds);
            }
        }
        NoteAst::Seq { items, .. } => {
            for item in items {
                collect_scopes_and_feeds(item, None, lines, scopes, feeds);
            }
        }
        NoteAst::Scalar { .. } => {}
    }
}

fn is_directive(name: &str) -> bool {
    crate::keys::is_include_key(name) || name == "import" || METADATA_KEYS.contains(&name)
}

fn mapping_notes(
    node: &NoteAst,
    lines: &[&str],
    feeds: &HashMap<String, Vec<(String, String)>>,
    prefix: &str,
) -> Vec<KeyNote> {
    let NoteAst::Map { entries, .. } = node else {
        return Vec::new();
    };
    if class_of_ast(node).is_some() || scope_of_ast(node).is_some() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (k, v) in entries {
        let NoteAst::Scalar { text: kname, .. } = k else {
            continue;
        };
        if kname == "<<" || scope_of_ast(v).is_some() {
            continue;
        }
        let path = format!("{prefix}.{kname}");
        out.push(KeyNote {
            name: kname.clone(),
            line: k.start_line() + 1,
            comment: comment_of(lines, k),
            feeds: feeds.get(&path).cloned().unwrap_or_default(),
            children: mapping_notes(v, lines, feeds, &path),
        });
    }
    out
}

/// Extract [`DocumentNotes`] from a YAML file path (resolving through search tiers / `pkg://`).
pub fn document_notes(path: impl AsRef<Path>) -> Result<DocumentNotes, ConfluidError> {
    let p_str = path.as_ref().to_string_lossy();
    let resolved = resolve_config_path(&p_str, None)?;
    let text = fs::read_to_string(&resolved)
        .map_err(|e| ConfluidError::file_not_found(format!("{}: {e}", resolved.display()), None))?;
    document_notes_from_str(&text)
}

/// Extract [`DocumentNotes`] directly from YAML source text.
pub fn document_notes_from_str(text: &str) -> Result<DocumentNotes, ConfluidError> {
    let Some(root) = compose_note_ast(text)? else {
        return Ok(DocumentNotes::default());
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut scopes = Vec::new();
    let mut feeds = HashMap::new();
    collect_scopes_and_feeds(&root, None, &lines, &mut scopes, &mut feeds);

    let NoteAst::Map { entries, .. } = &root else {
        return Ok(DocumentNotes {
            keys: Vec::new(),
            scopes,
        });
    };
    if class_of_ast(&root).is_some() {
        return Ok(DocumentNotes {
            keys: Vec::new(),
            scopes,
        });
    }

    let mut keys = Vec::new();
    for (k, v) in entries {
        let NoteAst::Scalar { text: kname, .. } = k else {
            continue;
        };
        if kname == "<<" || is_directive(kname) || scope_of_ast(v).is_some() {
            continue;
        }
        keys.push(KeyNote {
            name: kname.clone(),
            line: k.start_line() + 1,
            comment: comment_of(&lines, k),
            feeds: feeds.get(kname).cloned().unwrap_or_default(),
            children: mapping_notes(v, &lines, &feeds, kname),
        });
    }

    Ok(DocumentNotes { keys, scopes })
}
