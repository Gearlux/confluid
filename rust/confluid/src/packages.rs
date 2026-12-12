//! Pure-Rust `pkg://<distribution>/<path>` package config reference resolver (§33).
//!
//! Resolves config files shipped by installed distributions without invoking Python:
//! 1. Explicit `CONFLUID_PKG_PATH` (`dist=dir` entries or colon-separated search roots containing `<dist>/`).
//! 2. Python `.venv` (`$VIRTUAL_ENV` or `$PROJECT_ROOT/.venv`) `*.dist-info` metadata (`direct_url.json`
//!    editable checkouts per PEP 610, or wheel `RECORD` entries ending in `share/<canonical>/<path>`).
//! 3. Workspace sibling checkouts beside `$PROJECT_ROOT/workspace.toml` when `<root>/<dist>/pyproject.toml`
//!    or `<root>/<dist>/Cargo.toml` exists.
//!
//! Only the named distribution's own files are searched (never a prefix-sharing neighbour), and `..`
//! segments are refused with `ConfluidError::Configuration`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{ConfluidError, YamlLoc};

/// Scheme prefix identifying package config references (`"pkg://"`).
pub const PACKAGE_SCHEME: &str = "pkg://";
/// Standard wheel data subfolder (`share/<distribution>/<path>`).
pub const SHARE_DIR: &str = "share";

/// Returns `true` when `value` starts with `"pkg://"`.
#[inline]
pub fn is_package_reference(value: &str) -> bool {
    value.starts_with(PACKAGE_SCHEME)
}

/// Normalize a distribution name according to PEP 503 (`"My_Project.5G"` -> `"my-project-5g"`).
pub fn canonical_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch == '-' || ch == '_' || ch == '.' {
            if !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        }
    }
    out
}

fn refuse(reference: &str, why: &str, loc: Option<&YamlLoc>) -> ConfluidError {
    ConfluidError::config(
        format!("{reference}: a pkg:// reference {why} — write pkg://<distribution>/<path>"),
        loc,
    )
}

fn split_reference(
    reference: &str,
    loc: Option<&YamlLoc>,
) -> Result<(String, Vec<String>), ConfluidError> {
    let tail = reference
        .strip_prefix(PACKAGE_SCHEME)
        .ok_or_else(|| refuse(reference, "is missing pkg:// prefix", loc))?;
    let (dist_name, rest) = match tail.split_once('/') {
        Some((d, r)) => (d, r),
        None => (tail, ""),
    };
    if dist_name.is_empty() {
        return Err(refuse(reference, "names no distribution", loc));
    }
    let mut parts = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(refuse(reference, "uses '..'", loc));
        }
        parts.push(seg.to_string());
    }
    if parts.is_empty() {
        return Err(refuse(
            reference,
            &format!("names no file of {dist_name}"),
            loc,
        ));
    }
    Ok((dist_name.to_string(), parts))
}

#[derive(Debug)]
struct DistMetadata {
    name: String,
    version: String,
    dist_info_dir: PathBuf,
    site_packages_dir: PathBuf,
}

fn parse_metadata_header(text: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            break;
        }
        if let Some(rest) = line.strip_prefix("Name:") {
            name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("Version:") {
            version = Some(rest.trim().to_string());
        }
        if name.is_some() && version.is_some() {
            break;
        }
    }
    (name, version)
}

fn decode_file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // On Unix `file:///abs/path` -> `/abs/path`; percent-decode `%20` etc.
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(hex_str) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                    bytes.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    Some(PathBuf::from(decoded))
}

fn editable_checkout_from_dist_info(dist_info: &Path) -> Option<PathBuf> {
    let direct_url_path = dist_info.join("direct_url.json");
    let content = fs::read_to_string(direct_url_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&content).ok()?;
    let editable = val
        .get("dir_info")
        .and_then(|d| d.get("editable"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !editable {
        return None;
    }
    let url = val.get("url").and_then(serde_json::Value::as_str)?;
    let path = decode_file_url(url)?;
    fs::canonicalize(&path).ok().or(Some(path))
}

fn candidate_site_packages() -> Vec<PathBuf> {
    let mut venv_roots = Vec::new();
    if let Ok(v) = std::env::var("VIRTUAL_ENV") {
        if !v.trim().is_empty() {
            venv_roots.push(PathBuf::from(v));
        }
    }
    if let Ok(pr) = std::env::var("PROJECT_ROOT") {
        if !pr.trim().is_empty() {
            venv_roots.push(PathBuf::from(pr).join(".venv"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors() {
            let dot_venv = anc.join(".venv");
            if dot_venv.is_dir() {
                venv_roots.push(dot_venv);
                break;
            }
        }
    }

    let mut site_dirs = Vec::new();
    for venv in venv_roots {
        let lib = venv.join("lib");
        if let Ok(entries) = fs::read_dir(&lib) {
            for e in entries.flatten() {
                let p = e.path();
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("python"))
                {
                    let sp = p.join("site-packages");
                    if sp.is_dir() && !site_dirs.contains(&sp) {
                        site_dirs.push(sp);
                    }
                }
            }
        }
        let win_sp = venv.join("Lib").join("site-packages");
        if win_sp.is_dir() && !site_dirs.contains(&win_sp) {
            site_dirs.push(win_sp);
        }
    }
    site_dirs
}

fn find_installed_distribution(wanted_canon: &str) -> Option<DistMetadata> {
    for sp in candidate_site_packages() {
        let Ok(entries) = fs::read_dir(&sp) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !fname.ends_with(".dist-info") {
                continue;
            }
            let meta_path = path.join("METADATA");
            let Ok(meta_text) = fs::read_to_string(&meta_path) else {
                continue;
            };
            let (Some(name), version) = parse_metadata_header(&meta_text) else {
                continue;
            };
            if canonical_name(&name) == wanted_canon {
                return Some(DistMetadata {
                    name,
                    version: version.unwrap_or_else(|| "0.0.0".to_string()),
                    dist_info_dir: path,
                    site_packages_dir: sp,
                });
            }
        }
    }
    None
}

fn join_rel(base: &Path, parts: &[String]) -> PathBuf {
    let mut p = base.to_path_buf();
    for seg in parts {
        p.push(seg);
    }
    p
}

/// Resolve `pkg://<distribution>/<path>` to an existing file on disk.
///
/// Raises `ConfluidError::Configuration` on malformed `pkg://` syntax or `..`, and
/// `ConfluidError::ConfigFileNotFound` when the distribution or file does not exist.
pub fn resolve_package_reference(
    reference: &str,
    loc: Option<&YamlLoc>,
) -> Result<PathBuf, ConfluidError> {
    let (raw_dist, rel_parts) = split_reference(reference, loc)?;
    let canon = canonical_name(&raw_dist);
    let rel_display = rel_parts.join("/");

    // 1. Explicit `CONFLUID_PKG_PATH` (`dist=/path/to/checkout` or `/search/root` containing `<dist>/`).
    if let Ok(pkg_env) = std::env::var("CONFLUID_PKG_PATH") {
        for item in std::env::split_paths(&pkg_env) {
            let s = item.to_string_lossy();
            if let Some((k, v)) = s.split_once('=') {
                if canonical_name(k.trim()) == canon {
                    let root = PathBuf::from(v.trim());
                    let target = join_rel(&root, &rel_parts);
                    if target.is_file() {
                        return Ok(fs::canonicalize(&target).unwrap_or(target));
                    }
                    return Err(ConfluidError::file_not_found(
                        format!(
                            "{reference}: {raw_dist} ({}) has no {rel_display}",
                            root.display()
                        ),
                        loc,
                    ));
                }
            } else if item.is_dir() {
                // Exact child directory matching canonical or raw distribution name only (no prefix neighbour!).
                if let Ok(entries) = fs::read_dir(&item) {
                    for e in entries.flatten() {
                        let sub = e.path();
                        let Some(sub_name) = sub.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        if sub.is_dir() && canonical_name(sub_name) == canon {
                            let direct = join_rel(&sub, &rel_parts);
                            if direct.is_file() {
                                return Ok(fs::canonicalize(&direct).unwrap_or(direct));
                            }
                            let shared = join_rel(&item.join(SHARE_DIR).join(&canon), &rel_parts);
                            if shared.is_file() {
                                return Ok(fs::canonicalize(&shared).unwrap_or(shared));
                            }
                            return Err(ConfluidError::file_not_found(
                                format!(
                                    "{reference}: {sub_name} ({}) has no {rel_display}",
                                    sub.display()
                                ),
                                loc,
                            ));
                        }
                    }
                }
            }
        }
    }

    // 2. Installed Python `.dist-info` metadata (`direct_url.json` editable checkout or `RECORD`).
    if let Some(dist) = find_installed_distribution(&canon) {
        let label = format!("{} {}", dist.name, dist.version);
        if let Some(checkout) = editable_checkout_from_dist_info(&dist.dist_info_dir) {
            let candidate = join_rel(&checkout, &rel_parts);
            if candidate.is_file() {
                return Ok(candidate);
            }
            return Err(ConfluidError::file_not_found(
                format!(
                    "{reference}: {label} (editable, {}) has no {rel_display}",
                    checkout.display()
                ),
                loc,
            ));
        }

        let record_path = dist.dist_info_dir.join("RECORD");
        if let Ok(record_text) = fs::read_to_string(&record_path) {
            let mut wanted = vec![SHARE_DIR.to_string(), canonical_name(&dist.name)];
            wanted.extend(rel_parts.iter().cloned());
            for line in record_text.lines() {
                let rec_file = line.split(',').next().unwrap_or("").trim();
                if rec_file.is_empty() {
                    continue;
                }
                let rec_segs: Vec<&str> = rec_file.split('/').filter(|s| !s.is_empty()).collect();
                if rec_segs.len() >= wanted.len() {
                    let tail = &rec_segs[rec_segs.len() - wanted.len()..];
                    if tail.iter().zip(&wanted).all(|(a, b)| *a == b.as_str()) {
                        let located = dist.site_packages_dir.join(rec_file);
                        if located.is_file() {
                            return Ok(fs::canonicalize(&located).unwrap_or(located));
                        }
                    }
                }
            }
        }
        return Err(ConfluidError::file_not_found(
            format!("{reference}: {label} ships no {rel_display}"),
            loc,
        ));
    }

    // 3. Workspace checkout fallback (`$PROJECT_ROOT/workspace.toml`).
    if let Ok(pr) = std::env::var("PROJECT_ROOT") {
        let ws_root = PathBuf::from(pr);
        if ws_root.join("workspace.toml").is_file() {
            if let Ok(entries) = fs::read_dir(&ws_root) {
                for e in entries.flatten() {
                    let sub = e.path();
                    let Some(sub_name) = sub.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if sub.is_dir()
                        && canonical_name(sub_name) == canon
                        && (sub.join("pyproject.toml").is_file()
                            || sub.join("Cargo.toml").is_file())
                    {
                        let candidate = join_rel(&sub, &rel_parts);
                        if candidate.is_file() {
                            return Ok(fs::canonicalize(&candidate).unwrap_or(candidate));
                        }
                        return Err(ConfluidError::file_not_found(
                            format!(
                                "{reference}: {sub_name} (workspace, {}) has no {rel_display}",
                                sub.display()
                            ),
                            loc,
                        ));
                    }
                }
            }
        }
    }

    Err(ConfluidError::file_not_found(
        format!("{reference}: the distribution {raw_dist:?} is not installed"),
        loc,
    ))
}
