//! Reserved-key vocabulary that turns a plain YAML mapping into a `Fluid` marker.
//!
//! Leaf module: imports nothing from `confluid`.

/// Target callable discriminator (`_target_`).
pub const TARGET_KEY: &str = "_target_";
/// Deferred construction modifier (`_partial_`).
pub const PARTIAL_KEY: &str = "_partial_";
/// Reference discriminator (`_ref_`).
pub const REF_KEY: &str = "_ref_";
/// Removed clone key (`_clone_`), kept in `RESERVED_KEYS` so every spelling is refused with location.
pub const REMOVED_CLONE_KEY: &str = "_clone_";
/// Positive scope discriminator (`_scope_`).
pub const SCOPE_KEY: &str = "_scope_";
/// Negated scope discriminator (`_notscope_`).
pub const NOTSCOPE_KEY: &str = "_notscope_";

/// Every key that turns a plain mapping into a marker gate candidate.
pub const RESERVED_KEYS: &[&str] = &[
    TARGET_KEY,
    PARTIAL_KEY,
    REF_KEY,
    REMOVED_CLONE_KEY,
    SCOPE_KEY,
    NOTSCOPE_KEY,
];

/// Keys that decide which marker kind is built (`_partial_` is a modifier, not a discriminator).
pub const DISCRIMINATORS: &[&str] = &[TARGET_KEY, REF_KEY, SCOPE_KEY, NOTSCOPE_KEY];

/// Returns `true` when `key` is one of `RESERVED_KEYS`.
#[inline]
pub fn is_reserved_key(key: &str) -> bool {
    RESERVED_KEYS.contains(&key)
}
