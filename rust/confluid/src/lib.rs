//! # Confluid (Rust)
//!
//! Hierarchical YAML configuration and dependency-injection engine with 100% wire parity with
//! Python `confluid`:
//! - **`#[configurable]` & `ConfluidRegistry`** (`inventory`-powered link-time registration +
//!   runtime `register_callable`, 5-axis discovery indices, and `@axis=value` / `@axis=$key` selectors).
//! - **One entry door (`load` / `load_with` / `load_as`)** across all 9 passes and 4 stop stages
//!   (`Stage::{Raw, Document, Settled, Objects}`).
//! - **Dual YAML spellings, one IR**: authoring tags (`!class:`, `!partial:`, `!lazy:`, `!ref:`,
//!   `!scope:`, `!notscope:`) and machine plain keys (`_target_`, `_partial_`, `_ref_`, `_scope_`,
//!   `_notscope_`).
//! - **Document-order scoped broadcasting** (`bare`, `ClassName:`, `instance_name:`, `*`, `**`,
//!   wrapper shields, `NoBroadcast`, `extra_kwargs`).
//! - **Post-construction `configure()`**, `Partial<T>` deferred factories, `Shared<T>` and
//!   `SharedTrait<dyn Tr>` polymorphic DI, `dump()` / `dump_key()` round-trip serialization,
//!   `hydraide::emit` / `hydraide::check`, `document_notes`, and `sanitize_schema`.

extern crate self as confluid;

pub mod broadcast;
pub mod configurator;
pub mod dumper;
pub mod engine;
#[cfg(feature = "env")]
pub mod env;
pub mod error;
pub mod fluid;
pub mod hydraide;
pub mod keys;
pub mod loader;
pub mod merger;
pub mod notes;
pub mod packages;
pub mod registry;
pub mod report;
pub mod resolver;
pub mod schema;
pub mod scopes;
pub mod state;
pub mod traits;
pub mod validation;

/// Crate version read from `Cargo.toml` metadata (`CARGO_PKG_VERSION`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use confluid_macros::{configurable, output};

pub use crate::broadcast::{
    accepts_any_key, accepts_broadcast, accepts_key, declares_key, DictAtSlotKind, KeyScope, View,
};
pub use crate::configurator::{
    configure, configure_from_file, configure_named, configure_with, ConfigureOptions,
};
pub use crate::dumper::{
    clear_dump_spellings, dump, dump_key, dump_key_value, dump_value_with, dump_with,
    dumpable_kwargs, register_dump_spelling, to_markers, DumpKey, DumpOptions,
};
pub use crate::engine::{cast, flow_value, flow_with_kwargs};
pub use crate::error::{format_yaml_loc, ConfluidError, YamlLoc};
pub use crate::fluid::{
    MapKey, ObjectCell, ReferenceMarker, ScopeBlock, SharedObject, SharedTarget, TargetMarker,
    Value, ValueMap, ValueMapExt,
};
pub use crate::loader::{
    get_app_name, load, load_as, load_with, load_with_paths, parse_confluid_yaml,
    resolve_config_path, set_app_name, LoadInput, LoadOptions, Stage,
};
pub use crate::merger::{deep_merge, document_copy, expand_dotted_keys, expand_dotted_mapping};
pub use crate::notes::{
    document_notes, document_notes_from_str, DocumentNotes, KeyNote, ScopeNote,
};
pub use crate::packages::{canonical_name, is_package_reference, resolve_package_reference};
pub use crate::registry::{
    global_registry, parse_target_spec, ConfluidRegistry, EntryMarks, OutputSubmission,
    RegistryEntry, RegistryFilter, RegistrySnapshot, RegistrySubmission, SubmissionBuilder,
    SELECTOR_AXES,
};
pub use crate::report::{AppliedKey, Candidate, ConfigurationReport, FailedKey};
pub use crate::resolver::parse_value;
pub use crate::schema::{instance_paths, registry_schema, sanitize_schema, schema_of};
pub use crate::scopes::{
    default_scopes, discover_boolean_scopes, discover_dimension_values, discover_dimensions,
    normalize_active, parse_default_scopes, parse_scope_arg, resolve_scopes, DeclaredScopes,
};
pub use crate::state::{active_context, collect_report, current_context, refresh_log_gates};
pub use crate::traits::{
    make_shared_object, new_shared, shared_to_object, BroadcastPolicy, Configurable,
    ConfluidMapKey, ConfluidValue, InputSpec, IntoConfluidOutcome, Marks, OutputSpec, Partial,
    SchemaContext, Shared, SharedTrait, SlotSpec,
};
pub use crate::validation::{
    get_policy, reset_policy, set_policy, with_init_mode, FieldConstraints, ValidationMode,
    ValidationPolicy,
};

#[cfg(feature = "env")]
pub use crate::env::load_workspace_env;

/// Hidden macro support re-exports (`inventory`).
#[doc(hidden)]
pub mod __private {
    pub use inventory;
}
