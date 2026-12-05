//! Three-point validation policy (`CONFLUID_VALIDATE_INIT`, `CONFLUID_VALIDATE_YAML`,
//! `CONFLUID_VALIDATE_TOOL`) and field constraint / accepted-string rules.

use std::cell::Cell;
use std::sync::RwLock;

use loggair::get_logger;
use regex::Regex;

use crate::error::{ConfluidError, YamlLoc};

/// Enforcement mode at a validation point (`strict`, `warn`, or `off`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ValidationMode {
    /// Refuse invalid values with a located `ConstructionError`.
    #[default]
    Strict,
    /// Log a located warning via `loggair` and keep going when possible.
    Warn,
    /// Skip validation and accepted-string coercions.
    Off,
}

impl ValidationMode {
    /// Parse `"strict" | "warn" | "off"` (case-insensitive, trimmed), refusing typos.
    pub fn parse_mode(raw: &str, source: &str) -> Result<Self, ConfluidError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "strict" => Ok(Self::Strict),
            "warn" => Ok(Self::Warn),
            "off" => Ok(Self::Off),
            _ => Err(ConfluidError::ValidationMode {
                message: format!(
                    "invalid validation mode {raw:?} from {source}: expected 'strict', 'warn', or 'off'"
                ),
            }),
        }
    }

    /// Canonical lowercase string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Warn => "warn",
            Self::Off => "off",
        }
    }
}

/// Process-wide validation policy across the three entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidationPolicy {
    /// Direct programmatic construction.
    pub init: ValidationMode,
    /// YAML materialization (`load` / `configure`).
    pub yaml: ValidationMode,
    /// External CLI / MCP tool entry.
    pub tool: ValidationMode,
}

impl Default for ValidationPolicy {
    fn default() -> Self {
        Self {
            init: ValidationMode::Strict,
            yaml: ValidationMode::Strict,
            tool: ValidationMode::Strict,
        }
    }
}

static PROCESS_POLICY: RwLock<Option<ValidationPolicy>> = RwLock::new(None);

thread_local! {
    static INIT_OVERRIDE: Cell<Option<ValidationMode>> = const { Cell::new(None) };
}

fn read_env_mode(var: &str) -> Result<ValidationMode, ConfluidError> {
    match std::env::var(var) {
        Ok(val) if !val.trim().is_empty() => ValidationMode::parse_mode(&val, var),
        _ => Ok(ValidationMode::Strict),
    }
}

fn env_policy() -> Result<ValidationPolicy, ConfluidError> {
    Ok(ValidationPolicy {
        init: read_env_mode("CONFLUID_VALIDATE_INIT")?,
        yaml: read_env_mode("CONFLUID_VALIDATE_YAML")?,
        tool: read_env_mode("CONFLUID_VALIDATE_TOOL")?,
    })
}

/// Return the active `ValidationPolicy` (incorporating any context-local init override).
pub fn get_policy() -> Result<ValidationPolicy, ConfluidError> {
    let base = {
        let guard = PROCESS_POLICY.read().unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(p) => p,
            None => env_policy()?,
        }
    };
    let override_init = INIT_OVERRIDE.with(Cell::get);
    Ok(ValidationPolicy {
        init: override_init.unwrap_or(base.init),
        ..base
    })
}

/// Set the process-wide `ValidationPolicy` explicitly.
pub fn set_policy(
    init: Option<&str>,
    yaml: Option<&str>,
    tool: Option<&str>,
) -> Result<ValidationPolicy, ConfluidError> {
    let current = get_policy()?;
    let next = ValidationPolicy {
        init: match init {
            Some(s) => ValidationMode::parse_mode(s, "set_policy(init)")?,
            None => current.init,
        },
        yaml: match yaml {
            Some(s) => ValidationMode::parse_mode(s, "set_policy(yaml)")?,
            None => current.yaml,
        },
        tool: match tool {
            Some(s) => ValidationMode::parse_mode(s, "set_policy(tool)")?,
            None => current.tool,
        },
    };
    let mut guard = PROCESS_POLICY.write().unwrap_or_else(|e| e.into_inner());
    *guard = Some(next);
    Ok(next)
}

/// Reset explicit policy overrides back to reading `CONFLUID_VALIDATE_*` environment variables.
pub fn reset_policy() {
    let mut guard = PROCESS_POLICY.write().unwrap_or_else(|e| e.into_inner());
    *guard = None;
    INIT_OVERRIDE.with(|c| c.set(None));
}

/// Temporarily override `policy.init` for the duration of `f`.
pub fn with_init_mode<R>(mode: ValidationMode, f: impl FnOnce() -> R) -> R {
    let prev = INIT_OVERRIDE.with(|c| {
        let old = c.get();
        c.set(Some(mode));
        old
    });
    struct Guard(Option<ValidationMode>);
    impl Drop for Guard {
        fn drop(&mut self) {
            INIT_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let _guard = Guard(prev);
    f()
}

/// Declarative numeric and string constraints attached via `#[confluid(ge = ..., le = ...)]`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FieldConstraints {
    /// Minimum inclusive (`>=`).
    pub ge: Option<f64>,
    /// Maximum inclusive (`<=`).
    pub le: Option<f64>,
    /// Minimum exclusive (`>`).
    pub gt: Option<f64>,
    /// Maximum exclusive (`<`).
    pub lt: Option<f64>,
    /// Minimum length for strings/collections.
    pub min_len: Option<usize>,
    /// Maximum length for strings/collections.
    pub max_len: Option<usize>,
    /// Regular expression pattern for strings.
    pub pattern: Option<&'static str>,
}

impl FieldConstraints {
    /// Validate a numeric value under `mode`.
    pub fn check_number(
        &self,
        val: f64,
        target: &str,
        field: &str,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<(), ConfluidError> {
        if mode == ValidationMode::Off {
            return Ok(());
        }
        let mut problem = None;
        if let Some(ge) = self.ge {
            if val.partial_cmp(&ge) != Some(std::cmp::Ordering::Greater)
                && val.partial_cmp(&ge) != Some(std::cmp::Ordering::Equal)
            {
                problem = Some(format!("{target}.{field}: {val} must be >= {ge}"));
            }
        }
        if problem.is_none() {
            if let Some(le) = self.le {
                if val.partial_cmp(&le) != Some(std::cmp::Ordering::Less)
                    && val.partial_cmp(&le) != Some(std::cmp::Ordering::Equal)
                {
                    problem = Some(format!("{target}.{field}: {val} must be <= {le}"));
                }
            }
        }
        if problem.is_none() {
            if let Some(gt) = self.gt {
                if val.partial_cmp(&gt) != Some(std::cmp::Ordering::Greater) {
                    problem = Some(format!("{target}.{field}: {val} must be > {gt}"));
                }
            }
        }
        if problem.is_none() {
            if let Some(lt) = self.lt {
                if val.partial_cmp(&lt) != Some(std::cmp::Ordering::Less) {
                    problem = Some(format!("{target}.{field}: {val} must be < {lt}"));
                }
            }
        }
        if let Some(msg) = problem {
            return handle_violation(msg, mode, loc);
        }
        Ok(())
    }

    /// Validate a string or collection length (and pattern if applicable) under `mode`.
    pub fn check_len_and_pattern(
        &self,
        len: usize,
        text: Option<&str>,
        target: &str,
        field: &str,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<(), ConfluidError> {
        if mode == ValidationMode::Off {
            return Ok(());
        }
        if let Some(min_l) = self.min_len {
            if len < min_l {
                return handle_violation(
                    format!("{target}.{field}: length {len} must be >= {min_l}"),
                    mode,
                    loc,
                );
            }
        }
        if let Some(max_l) = self.max_len {
            if len > max_l {
                return handle_violation(
                    format!("{target}.{field}: length {len} must be <= {max_l}"),
                    mode,
                    loc,
                );
            }
        }
        if let (Some(pat), Some(s)) = (self.pattern, text) {
            if let Ok(re) = Regex::new(pat) {
                if !re.is_match(s) {
                    return handle_violation(
                        format!("{target}.{field}: {s:?} does not match pattern {pat:?}"),
                        mode,
                        loc,
                    );
                }
            }
        }
        Ok(())
    }

    /// Apply constraints onto a JSON Schema property object.
    pub fn apply_to_schema(&self, schema: &mut serde_json::Map<String, serde_json::Value>) {
        if let Some(ge) = self.ge {
            schema.insert("minimum".into(), serde_json::json!(ge));
        }
        if let Some(le) = self.le {
            schema.insert("maximum".into(), serde_json::json!(le));
        }
        if let Some(gt) = self.gt {
            schema.insert("exclusiveMinimum".into(), serde_json::json!(gt));
        }
        if let Some(lt) = self.lt {
            schema.insert("exclusiveMaximum".into(), serde_json::json!(lt));
        }
        if let Some(min_l) = self.min_len {
            schema.insert("minLength".into(), serde_json::json!(min_l));
        }
        if let Some(max_l) = self.max_len {
            schema.insert("maxLength".into(), serde_json::json!(max_l));
        }
        if let Some(pat) = self.pattern {
            schema.insert("pattern".into(), serde_json::json!(pat));
        }
    }
}

pub(crate) fn handle_violation(
    msg: String,
    mode: ValidationMode,
    loc: Option<&YamlLoc>,
) -> Result<(), ConfluidError> {
    match mode {
        ValidationMode::Strict => Err(ConfluidError::construction(msg, loc)),
        ValidationMode::Warn => {
            let logger = get_logger("confluid.validation");
            let rendered = crate::error::with_loc(msg, loc);
            loggair::warning!(logger, "{rendered}");
            Ok(())
        }
        ValidationMode::Off => Ok(()),
    }
}
