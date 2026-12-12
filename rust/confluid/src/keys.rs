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

/// The directive that pastes other documents into a mapping, where it stands.
pub const INCLUDE_KEY: &str = "include";
/// A SECOND (third, …) `include:` of one mapping, as the loader keeps it: YAML holds a mapping's keys once, so the
/// parser numbers each repeat `include\0<n>` — a key no document can spell — and every reader of the directive
/// asks [`is_include_key`]. Each is pasted at its own line (architecture record 45).
pub const REPEATED_INCLUDE_PREFIX: &str = "include\0";

/// Whether `key` is an `include:` directive of its mapping — the first one written, or a repeat.
#[inline]
pub fn is_include_key(key: &str) -> bool {
    key == INCLUDE_KEY || key.starts_with(REPEATED_INCLUDE_PREFIX)
}
