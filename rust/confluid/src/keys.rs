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
/// What a FURTHER include of one mapping starts with: `include-<name>:` (`include-settings: mine.settings.yaml`).
/// YAML holds a mapping's keys once, so each include of a mapping is a key of its own, pasted at its own line
/// (architecture record 45). The hyphen is what names the directive: no parameter name can hold one, so a setting
/// such as `include_data` stays a setting. Every reader of the directive asks [`is_include_key`].
pub const NAMED_INCLUDE_PREFIX: &str = "include-";

/// Whether `key` is an include directive of its mapping — `include:`, or a named `include-<name>:`.
#[inline]
pub fn is_include_key(key: &str) -> bool {
    key == INCLUDE_KEY || key.starts_with(NAMED_INCLUDE_PREFIX)
}
