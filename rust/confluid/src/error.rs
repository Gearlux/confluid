//! Typed error hierarchy and 1-based YAML source locations (`file:line:col`).

use std::fmt;
use thiserror::Error;

/// 1-based YAML source location: `(filename, line, column)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct YamlLoc {
    /// Source file path, or `None` when loaded from an in-memory string.
    pub file: Option<String>,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number.
    pub col: usize,
}

impl YamlLoc {
    /// Create a new 1-based YAML location.
    pub fn new(file: Option<String>, line: usize, col: usize) -> Self {
        Self { file, line, col }
    }

    /// Format as `"path/to.yaml:line:col"` or `"<config>:line:col"`.
    pub fn format_short(&self) -> String {
        let head = self.file.as_deref().unwrap_or("<config>");
        format!("{head}:{}:{}", self.line, self.col)
    }

    /// Format as `" at path/to.yaml:line:col"`.
    pub fn at_suffix(&self) -> String {
        format!(" at {}", self.format_short())
    }
}

impl fmt::Display for YamlLoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_short())
    }
}

/// Render an optional `YamlLoc` as `"path/to.yaml:line:col"` or `""`.
pub fn format_yaml_loc(loc: Option<&YamlLoc>) -> String {
    loc.map(YamlLoc::format_short).unwrap_or_default()
}

pub(crate) fn with_loc(msg: impl Into<String>, loc: Option<&YamlLoc>) -> String {
    let base = msg.into();
    match loc {
        Some(l) => {
            let formatted = l.format_short();
            if base.contains(&formatted) {
                base
            } else {
                format!("{base} at {formatted}")
            }
        }
        None => base,
    }
}

/// Root error type for all `confluid` operations.
#[derive(Debug, Error)]
pub enum ConfluidError {
    /// Malformed or invalid configuration content.
    #[error("{message}")]
    Configuration {
        /// Human-readable message (including `file:line:col` when available).
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// Multiple registered targets share a short name without disambiguating selector.
    #[error("{message}")]
    AmbiguousClass {
        /// Human-readable message listing candidates.
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// A target name could not be resolved in the registry.
    #[error("{message}")]
    UnknownClass {
        /// Human-readable message.
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// Cycle detected in `include:` chain.
    #[error("{message}")]
    CircularInclude {
        /// Human-readable cycle chain.
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// Referenced configuration file or `pkg://` asset does not exist.
    #[error("{message}")]
    ConfigFileNotFound {
        /// Human-readable message listing searched locations.
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// A `!ref:` / `_ref_` / `${ref:}` path could not be resolved.
    #[error("{message}")]
    ReferenceResolution {
        /// Human-readable message.
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// Invalid scope activation, malformed `!scope:`, or undeclared bare scope.
    #[error("{message}")]
    Scope {
        /// Human-readable message.
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// Failure constructing or validating a configurable target.
    #[error("{message}")]
    Construction {
        /// Human-readable message.
        message: String,
        /// Optional structured source location.
        loc: Option<YamlLoc>,
    },
    /// Invalid validation mode (`CONFLUID_VALIDATE_*` or `set_policy`).
    #[error("{message}")]
    ValidationMode {
        /// Human-readable message.
        message: String,
    },
    /// Invalid `@configurable` / `register` definition.
    #[error("{message}")]
    ConfigurableDefinition {
        /// Human-readable message.
        message: String,
    },
    /// Error loading workspace `.env`.
    #[error("{message}")]
    WorkspaceEnv {
        /// Human-readable message.
        message: String,
    },
}

impl ConfluidError {
    /// Construct a `Configuration` error with optional YAML location.
    pub fn config(msg: impl Into<String>, loc: Option<&YamlLoc>) -> Self {
        Self::Configuration {
            message: with_loc(msg, loc),
            loc: loc.cloned(),
        }
    }

    /// Construct an `UnknownClass` error with optional YAML location.
    pub fn unknown_class(name: &str, loc: Option<&YamlLoc>) -> Self {
        Self::UnknownClass {
            message: with_loc(format!("Cannot resolve class: {name}"), loc),
            loc: loc.cloned(),
        }
    }

    /// Construct an `AmbiguousClass` error with optional YAML location.
    pub fn ambiguous_class(name: &str, candidates: &[String], loc: Option<&YamlLoc>) -> Self {
        Self::AmbiguousClass {
            message: with_loc(
                format!(
                    "Ambiguous class name '{name}' matches {} targets: {}. Disambiguate with a dotted key or `@axis=value` selector.",
                    candidates.len(),
                    candidates.join(", ")
                ),
                loc,
            ),
            loc: loc.cloned(),
        }
    }

    /// Construct a `CircularInclude` error.
    pub fn circular_include(msg: impl Into<String>, loc: Option<&YamlLoc>) -> Self {
        Self::CircularInclude {
            message: with_loc(msg, loc),
            loc: loc.cloned(),
        }
    }

    /// Construct a `ConfigFileNotFound` error.
    pub fn file_not_found(msg: impl Into<String>, loc: Option<&YamlLoc>) -> Self {
        Self::ConfigFileNotFound {
            message: with_loc(msg, loc),
            loc: loc.cloned(),
        }
    }

    /// Construct a `ReferenceResolution` error.
    pub fn reference(msg: impl Into<String>, loc: Option<&YamlLoc>) -> Self {
        Self::ReferenceResolution {
            message: with_loc(msg, loc),
            loc: loc.cloned(),
        }
    }

    /// Construct a `Scope` error.
    pub fn scope(msg: impl Into<String>, loc: Option<&YamlLoc>) -> Self {
        Self::Scope {
            message: with_loc(msg, loc),
            loc: loc.cloned(),
        }
    }

    /// Construct a `Construction` error.
    pub fn construction(msg: impl Into<String>, loc: Option<&YamlLoc>) -> Self {
        Self::Construction {
            message: with_loc(msg, loc),
            loc: loc.cloned(),
        }
    }

    /// Missing required field during construction.
    pub fn missing_required(target: &str, field: &str, loc: Option<&YamlLoc>) -> Self {
        Self::construction(
            format!("missing required parameter '{field}' when constructing '{target}'"),
            loc,
        )
    }

    /// Missing `#[confluid(mandatory)]` field without a default during construction.
    pub fn missing_mandatory(target: &str, field: &str, loc: Option<&YamlLoc>) -> Self {
        Self::construction(
            format!("mandatory parameter '{field}' must be explicitly supplied for '{target}'"),
            loc,
        )
    }

    /// Return the attached `YamlLoc`, if any.
    pub fn loc(&self) -> Option<&YamlLoc> {
        match self {
            Self::Configuration { loc, .. }
            | Self::AmbiguousClass { loc, .. }
            | Self::UnknownClass { loc, .. }
            | Self::CircularInclude { loc, .. }
            | Self::ConfigFileNotFound { loc, .. }
            | Self::ReferenceResolution { loc, .. }
            | Self::Scope { loc, .. }
            | Self::Construction { loc, .. } => loc.as_ref(),
            Self::ValidationMode { .. }
            | Self::ConfigurableDefinition { .. }
            | Self::WorkspaceEnv { .. } => None,
        }
    }
}
