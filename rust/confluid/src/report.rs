//! Configuration reporting (`ConfigurationReport` — applied, failed, unused keys, and `explain`).
//!
//! Leaf module: depends only on `std`, `indexmap`, and `loggair`.

use indexmap::IndexMap;

/// Truncate a value representation to at most `limit` characters so reports never retain large
/// live objects or unbounded strings.
pub fn short_repr(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        text.to_string()
    } else {
        let head: String = chars[..limit.saturating_sub(1)].iter().collect();
        format!("{head}…")
    }
}

/// One document source that competed to set a key on one object, in document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Origin label (`"bare"`, `"block 'Trainer'"`, `"glob '**'"`, `"own"`, etc.).
    pub origin: String,
    /// Bounded string representation of the candidate value.
    pub value: String,
    /// Position index in the receiver's visible document view (higher wins).
    pub pos: usize,
}

/// One effective (last-write-wins) override applied to an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedKey {
    /// Attribute / parameter name.
    pub key: String,
    /// Receiver label (`"Trainer"` or `"Trainer 'encoder'"`).
    pub target: String,
    /// Winning origin label.
    pub origin: String,
    /// Winning value bounded representation.
    pub value: String,
    /// Optional diagnostic note.
    pub note: Option<String>,
    /// Competing candidates in document order (populated only when `len > 1`).
    pub contest: Vec<Candidate>,
}

/// One override that could not apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedKey {
    /// Attribute / parameter name.
    pub key: String,
    /// Receiver label.
    pub target: String,
    /// Reason (`"unknown-attribute"` or `"validation"`).
    pub reason: String,
    /// Optional detail message.
    pub detail: Option<String>,
}

/// Accumulator for a single `load()` or `configure()` pass.
#[derive(Debug, Clone, Default)]
pub struct ConfigurationReport {
    /// Applied effective assignments.
    pub applied: Vec<AppliedKey>,
    /// Failed assignments.
    pub failed: Vec<FailedKey>,
    config_keys: IndexMap<String, bool>,
}

impl ConfigurationReport {
    /// Create an empty report.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an effective assignment and its contest ledger (stored only when `candidates.len() > 1`).
    pub fn record_applied(
        &mut self,
        key: impl Into<String>,
        target: impl Into<String>,
        origin: impl Into<String>,
        value_repr: &str,
        note: Option<String>,
        candidates: &[(String, String, usize)],
    ) {
        let contest = if candidates.len() > 1 {
            candidates
                .iter()
                .map(|(o, v, p)| Candidate {
                    origin: o.clone(),
                    value: short_repr(v, 48),
                    pos: *p,
                })
                .collect()
        } else {
            Vec::new()
        };
        self.applied.push(AppliedKey {
            key: key.into(),
            target: target.into(),
            origin: origin.into(),
            value: short_repr(value_repr, 48),
            note,
            contest,
        });
    }

    /// Record a failed key assignment.
    pub fn record_failed(
        &mut self,
        key: impl Into<String>,
        target: impl Into<String>,
        reason: impl Into<String>,
        detail: Option<String>,
    ) {
        self.failed.push(FailedKey {
            key: key.into(),
            target: target.into(),
            reason: reason.into(),
            detail,
        });
    }

    /// Register candidate top-level document keys (idempotent; preserves `used == true`).
    pub fn add_config_keys<I, S>(&mut self, keys: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for k in keys {
            self.config_keys.entry(k.into()).or_insert(false);
        }
    }

    /// Mark a candidate key as used, also satisfying `**.{key}` and `*.{key}` glob registrations.
    pub fn mark_used(&mut self, key: &str) {
        if let Some(slot) = self.config_keys.get_mut(key) {
            *slot = true;
        }
        for glob in [format!("**.{key}"), format!("*.{key}")] {
            if let Some(slot) = self.config_keys.get_mut(&glob) {
                *slot = true;
            }
        }
    }

    /// Registered document keys that matched nothing, in document order.
    pub fn unused(&self) -> Vec<String> {
        self.config_keys
            .iter()
            .filter_map(|(k, &used)| if !used { Some(k.clone()) } else { None })
            .collect()
    }

    /// Short one-line summary (`"N applied, M failed, K unused"`).
    pub fn summary(&self) -> String {
        format!(
            "{} applied, {} failed, {} unused",
            self.applied.len(),
            self.failed.len(),
            self.unused().len()
        )
    }

    /// Render the precedence contest for `key` (optionally filtered to `target`) in document order.
    pub fn explain(&self, key: &str, target: Option<&str>) -> String {
        let matches: Vec<&AppliedKey> = self
            .applied
            .iter()
            .filter(|a| a.key == key && target.map_or(true, |t| a.target == t))
            .collect();
        if matches.is_empty() {
            if self.config_keys.get(key) == Some(&false) {
                return format!("{key}: unused (no target accepted this key)");
            }
            return format!("{key}: no recorded assignment");
        }
        let mut sections = Vec::new();
        for entry in matches {
            let mut lines = vec![format!(
                "{} on {} = {}",
                entry.key, entry.target, entry.value
            )];
            if entry.contest.is_empty() {
                lines.push(format!(
                    "  ✓ {:<18} {:<12} applied",
                    entry.origin, entry.value
                ));
            } else {
                let last_idx = entry.contest.len() - 1;
                for (i, c) in entry.contest.iter().enumerate() {
                    if i == last_idx {
                        lines.push(format!(
                            "  ✓ #{:<3} {:<18} {:<12} applied",
                            c.pos, c.origin, c.value
                        ));
                    } else {
                        lines.push(format!(
                            "    #{:<3} {:<18} {:<12} beaten — earlier in the document",
                            c.pos, c.origin, c.value
                        ));
                    }
                }
            }
            sections.push(lines.join("\n"));
        }
        sections.join("\n\n")
    }
}
