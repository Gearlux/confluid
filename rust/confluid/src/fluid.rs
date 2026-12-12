//! Core `Fluid` IR markers (`TargetMarker`, `ReferenceMarker`, `ScopeBlock`), `Value` tree,
//! and live `SharedObject` handles.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, RwLock};

use indexmap::IndexMap;

use crate::error::{ConfluidError, YamlLoc};
use crate::validation::ValidationMode;

/// Key in a YAML / Confluid mapping (`String` or `i64`, supporting integer-keyed YAML maps).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MapKey {
    /// Standard string key.
    Str(String),
    /// Integer key (e.g. `{1: "class_a"}`).
    Int(i64),
}

impl MapKey {
    /// Borrow as `&str` if this is `MapKey::Str`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            Self::Int(_) => None,
        }
    }

    /// Render key as a string.
    pub fn to_key_string(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Int(i) => i.to_string(),
        }
    }
}

impl fmt::Display for MapKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(s) => f.write_str(s),
            Self::Int(i) => write!(f, "{i}"),
        }
    }
}

impl From<&str> for MapKey {
    fn from(s: &str) -> Self {
        Self::Str(s.to_string())
    }
}

impl From<String> for MapKey {
    fn from(s: String) -> Self {
        Self::Str(s)
    }
}

impl From<i64> for MapKey {
    fn from(i: i64) -> Self {
        Self::Int(i)
    }
}

/// Ordered mapping type preserving exact YAML document order.
pub type ValueMap = IndexMap<MapKey, Value>;

/// Helper methods on `ValueMap` for ergonomic string-key access.
pub trait ValueMapExt {
    /// Look up by `&str`.
    fn get_str(&self, key: &str) -> Option<&Value>;
    /// Look up mutably by `&str`.
    fn get_str_mut(&mut self, key: &str) -> Option<&mut Value>;
    /// Insert a string key.
    fn insert_str(&mut self, key: impl Into<String>, val: Value) -> Option<Value>;
    /// Remove a string key preserving order.
    fn remove_str(&mut self, key: &str) -> Option<Value>;
    /// Check if a string key is present.
    fn contains_str(&self, key: &str) -> bool;
}

impl ValueMapExt for ValueMap {
    fn get_str(&self, key: &str) -> Option<&Value> {
        self.get(&MapKey::Str(key.to_string()))
    }

    fn get_str_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.get_mut(&MapKey::Str(key.to_string()))
    }

    fn insert_str(&mut self, key: impl Into<String>, val: Value) -> Option<Value> {
        self.insert(MapKey::Str(key.into()), val)
    }

    fn remove_str(&mut self, key: &str) -> Option<Value> {
        self.shift_remove(&MapKey::Str(key.to_string()))
    }

    fn contains_str(&self, key: &str) -> bool {
        self.contains_key(&MapKey::Str(key.to_string()))
    }
}

/// Live origin attached by `to_markers` so `configure()` maps settled markers back onto
/// the exact live `SharedObject` or deferred `SharedTarget` they came from.
#[derive(Debug, Clone)]
pub(crate) enum LiveOrigin {
    Object(SharedObject),
    Marker(SharedTarget),
}

/// Deferred target marker (`Target` when `partial == false`, `PartialClass` when `partial == true`).
///
/// Exactly one marker type with two construction modes controlled solely by `partial`.
#[derive(Debug, Clone)]
pub struct TargetMarker {
    /// Target specification (`"Model"`, `"pkg.mod.Model"`, or `"FourierOp@group=fft/torch"`).
    pub target: String,
    /// `false` for eager `!class:` / `_target_`; `true` for deferred `!partial:` / `!lazy:` / `_partial_: true`.
    pub partial: bool,
    /// Ordered keyword arguments on the marker.
    pub kwargs: IndexMap<String, Value>,
    /// Source YAML location for diagnostics (never read for precedence).
    pub yaml_loc: Option<YamlLoc>,
    /// Engine bookkeeping: keys addressed directly at this node (`None` if never scanned against a document).
    pub(crate) addressed_keys: Option<BTreeSet<String>>,
    /// Engine bookkeeping: `true` once ordered merge has settled own-kwargs vs bare broadcasts.
    pub(crate) order_resolved: bool,
    /// Engine bookkeeping: per dict-valued kwarg, bare keys positioned later in the document.
    pub(crate) late_bare_keys: BTreeMap<String, BTreeSet<String>>,
    /// Engine bookkeeping (BC4): per kwarg delivered by a top-level dotted line, sibling keys it out-positioned.
    pub(crate) dotted_out_positioned: BTreeMap<String, BTreeSet<String>>,
    /// Configurator bookkeeping (`__confluid_live__`): live instance or deferred marker this marker represents.
    pub(crate) live_origin: Option<LiveOrigin>,
}

impl TargetMarker {
    /// Create a new `Target` (`partial = false`).
    pub fn new_target(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            partial: false,
            kwargs: IndexMap::new(),
            yaml_loc: None,
            addressed_keys: None,
            order_resolved: false,
            late_bare_keys: BTreeMap::new(),
            dotted_out_positioned: BTreeMap::new(),
            live_origin: None,
        }
    }

    /// Create a new `PartialClass` (`partial = true`).
    pub fn new_partial(target: impl Into<String>) -> Self {
        Self {
            partial: true,
            ..Self::new_target(target)
        }
    }

    /// Attach a `kwarg` in builder style.
    pub fn with_kwarg(mut self, key: impl Into<String>, val: Value) -> Self {
        self.kwargs.insert(key.into(), val);
        self
    }

    /// Stamp source location.
    pub fn with_loc(mut self, loc: Option<YamlLoc>) -> Self {
        self.yaml_loc = loc;
        self
    }

    /// Deep structural copy of this marker (preserving `yaml_loc` and `dotted_out_positioned`).
    pub fn deep_copy(&self, memo: &mut HashMap<usize, SharedTarget>) -> SharedTarget {
        let mut cloned_kwargs = IndexMap::with_capacity(self.kwargs.len());
        for (k, v) in &self.kwargs {
            cloned_kwargs.insert(k.clone(), v.deep_copy_with_memo(memo));
        }
        Arc::new(RwLock::new(Self {
            target: self.target.clone(),
            partial: self.partial,
            kwargs: cloned_kwargs,
            yaml_loc: self.yaml_loc.clone(),
            addressed_keys: self.addressed_keys.clone(),
            order_resolved: self.order_resolved,
            late_bare_keys: self.late_bare_keys.clone(),
            dotted_out_positioned: self.dotted_out_positioned.clone(),
            live_origin: self.live_origin.clone(),
        }))
    }
}

/// Shared handle to a `TargetMarker` so `${ref:}` shares markers by pointer identity.
pub type SharedTarget = Arc<RwLock<TargetMarker>>;

/// Read engine bookkeeping `addressed_keys` from a `TargetMarker`.
pub fn addressed_keys_of(marker: &TargetMarker) -> Option<&BTreeSet<String>> {
    marker.addressed_keys.as_ref()
}

/// Read engine bookkeeping `order_resolved` from a `TargetMarker`.
pub fn is_order_resolved(marker: &TargetMarker) -> bool {
    marker.order_resolved
}

/// Read engine bookkeeping `late_bare_keys` from a `TargetMarker`.
pub fn late_bare_keys_of(marker: &TargetMarker) -> &BTreeMap<String, BTreeSet<String>> {
    &marker.late_bare_keys
}

/// Read engine bookkeeping `dotted_out_positioned` (BC4) from a `TargetMarker`.
pub fn dotted_positions_of(marker: &TargetMarker) -> &BTreeMap<String, BTreeSet<String>> {
    &marker.dotted_out_positioned
}

/// Late-bound reference marker (`!ref:path`, `_ref_: path`, or `${ref:path}`).
#[derive(Debug, Clone)]
pub struct ReferenceMarker {
    /// Target path in the configuration tree.
    pub path: String,
    /// Optional tuning kwargs written directly on the reference (`fold_reference_kwargs`).
    pub kwargs: IndexMap<String, Value>,
    /// Source YAML location.
    pub yaml_loc: Option<YamlLoc>,
}

impl ReferenceMarker {
    /// Construct a reference marker.
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kwargs: IndexMap::new(),
            yaml_loc: None,
        }
    }
}

/// Conditional scope block (`!scope:` / `!notscope:` or `_scope_` / `_notscope_`).
#[derive(Debug, Clone)]
pub struct ScopeBlock {
    /// Dimension conditions (`dim -> Some(value)` for keyed, `dim -> None` for boolean).
    /// All entries must match (or not match when `negate == true`).
    pub dims: IndexMap<String, Option<String>>,
    /// `true` for `!notscope:` / `_notscope_`.
    pub negate: bool,
    /// Wrapped contents (mapping, sequence, scalar, or marker).
    pub contents: Box<Value>,
    /// Source YAML location.
    pub yaml_loc: Option<YamlLoc>,
}

/// Object-safe dynamic interface implemented for every `T: Configurable`.
pub trait DynConfigurable: Send + Sync {
    /// Underlying `Any` reference for concrete downcasting.
    fn as_any(&self) -> &dyn Any;
    /// Underlying mutable `Any` reference.
    fn as_any_mut(&mut self) -> &mut dyn Any;
    /// Concrete `TypeId`.
    fn concrete_type_id(&self) -> TypeId;
    ///Registered short name.
    fn registered_name(&self) -> &'static str;
    /// Canonical registry key (`module.Name`).
    fn canonical_key(&self) -> String;
    /// Declared slot names in declaration order.
    fn slot_names(&self) -> Vec<&'static str>;
    /// Read a declared slot's current value without invoking computed `@output` methods.
    fn get_slot_value(&self, name: &str) -> Option<Value>;
    /// Set a declared slot's value in place.
    fn set_slot_value(
        &mut self,
        name: &str,
        val: Value,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<bool, ConfluidError>;
    /// Extra kwargs map if the struct has `#[confluid(extra_kwargs)]`.
    fn extra_kwargs_map(&self) -> Option<IndexMap<String, Value>>;
    /// Mutate an entry in `#[confluid(extra_kwargs)]` if supported.
    fn set_extra_kwarg(&mut self, name: String, val: Value) -> bool;
    /// Run post-order `solidify()` hook.
    fn run_solidify(&mut self) -> Result<(), ConfluidError>;
    /// Reconstruct a fresh concrete `Box<dyn Any>` from current slots merged over `captured`.
    fn rebuild_boxed(
        &self,
        captured: &IndexMap<String, Value>,
        mode: ValidationMode,
    ) -> Result<Box<dyn Any>, ConfluidError>;
    /// Human-readable debug label.
    fn debug_label(&self) -> String;
}

type TraitCasterFn = dyn Fn(TypeId) -> Option<Box<dyn Any + Send + Sync>> + Send + Sync + 'static;

/// Reference-counted live configurable instance with captured construction metadata.
///
/// Shares the exact underlying `Arc<RwLock<T>>` with `Shared<T>` and `SharedTrait<dyn Tr>` so
/// in-place `configure()` mutations are immediately visible through every typed handle.
pub struct ObjectCell {
    /// Concrete `TypeId` of the wrapped struct.
    pub type_id: TypeId,
    /// Stable heap address of the underlying `RwLock<T>` for pointer-identity deduplication.
    pub raw_ptr: usize,
    /// Canonical registry key (`module.StructName`).
    pub registry_key: String,
    /// Registered short name (`"Adam"`).
    pub short_name: String,
    /// Live mutable instance (`Arc<RwLock<T>>` unsized to `Arc<RwLock<dyn DynConfigurable>>`).
    pub instance: Arc<RwLock<dyn DynConfigurable>>,
    /// Type-erased `Arc<RwLock<T>>` for zero-copy downcasting to `Shared<T>`.
    pub concrete_arc: Box<dyn Any + Send + Sync>,
    /// Captured constructor kwargs (`__confluid_kwargs__`) for eager/fallback `dump()`.
    pub captured_kwargs: RwLock<IndexMap<String, Value>>,
    /// Captured extra post-init attributes (`__confluid_extra__`).
    pub extra_attrs: RwLock<IndexMap<String, Value>>,
    /// Optional trait-object upcaster closure (`TypeId::of::<dyn MyTrait>() -> Arc<RwLock<dyn MyTrait>>`).
    pub trait_caster: Option<Box<TraitCasterFn>>,
}

impl ObjectCell {
    /// Identity key shared across every `ObjectCell` / `Shared<T>` pointing to the same allocation.
    #[inline]
    pub fn identity_ptr(&self) -> usize {
        self.raw_ptr
    }
}

impl fmt::Debug for ObjectCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = self
            .instance
            .read()
            .map(|g| g.debug_label())
            .unwrap_or_else(|_| self.short_name.clone());
        write!(f, "Object({label})")
    }
}

/// Shared handle to a live built configurable object.
pub type SharedObject = Arc<ObjectCell>;

/// Universal value representation across all 9 Confluid lifecycle passes.
#[derive(Debug, Clone)]
pub enum Value {
    /// YAML `null` / `~`.
    Null,
    /// Boolean scalar.
    Bool(bool),
    /// Signed 64-bit integer scalar.
    Int(i64),
    /// 64-bit float scalar.
    Float(f64),
    /// UTF-8 string scalar.
    Str(String),
    /// Ordered sequence.
    Seq(Vec<Value>),
    /// Insertion-ordered mapping.
    Map(ValueMap),
    /// `Target` (`partial == false`) or `PartialClass` (`partial == true`) Fluid marker.
    Target(SharedTarget),
    /// `Reference` Fluid marker (`_ref_` / `!ref:` / `${ref:}`).
    Reference(ReferenceMarker),
    /// Conditional `ScopeBlock` (`_scope_` / `_notscope_`), resolved in Pass 4.
    Scope(ScopeBlock),
    /// Live materialized configurable object (Passes 8–9).
    Object(SharedObject),
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Int(a), Self::Float(b)) => (*a as f64) == *b,
            (Self::Float(a), Self::Int(b)) => *a == (*b as f64),
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Seq(a), Self::Seq(b)) => a == b,
            (Self::Map(a), Self::Map(b)) => a == b,
            (Self::Target(a), Self::Target(b)) => {
                if Arc::ptr_eq(a, b) {
                    return true;
                }
                let ga = a.read().unwrap_or_else(|e| e.into_inner());
                let gb = b.read().unwrap_or_else(|e| e.into_inner());
                ga.target == gb.target && ga.partial == gb.partial && ga.kwargs == gb.kwargs
            }
            (Self::Reference(a), Self::Reference(b)) => a.path == b.path && a.kwargs == b.kwargs,
            (Self::Scope(a), Self::Scope(b)) => {
                a.dims == b.dims && a.negate == b.negate && a.contents == b.contents
            }
            (Self::Object(a), Self::Object(b)) => a.raw_ptr == b.raw_ptr,
            _ => false,
        }
    }
}

impl Value {
    /// Convenience constructor for an empty `Value::Map`.
    pub fn empty_map() -> Self {
        Self::Map(IndexMap::new())
    }

    /// Borrow as `&ValueMap` if this is `Value::Map`.
    pub fn as_map(&self) -> Option<&ValueMap> {
        match self {
            Self::Map(m) => Some(m),
            _ => None,
        }
    }

    /// Borrow mutably as `&mut ValueMap` if this is `Value::Map`.
    pub fn as_map_mut(&mut self) -> Option<&mut ValueMap> {
        match self {
            Self::Map(m) => Some(m),
            _ => None,
        }
    }

    /// Borrow as `&[Value]` if this is `Value::Seq`.
    pub fn as_seq(&self) -> Option<&[Value]> {
        match self {
            Self::Seq(s) => Some(s.as_slice()),
            _ => None,
        }
    }

    /// Borrow as `&str` if this is `Value::Str`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Return `i64` if `Value::Int`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// Return `f64` if `Value::Float` or `Value::Int`.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(i) => Some(*i as f64),
            _ => None,
        }
    }

    /// Return `bool` if `Value::Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// True if `self` is a scalar (`Null`, `Bool`, `Int`, `Float`, `Str`).
    pub fn is_scalar(&self) -> bool {
        matches!(
            self,
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Float(_) | Self::Str(_)
        )
    }

    /// True if `self` is a Fluid marker (`Target` or `Reference`).
    pub fn is_fluid(&self) -> bool {
        matches!(self, Self::Target(_) | Self::Reference(_))
    }

    /// Look up a top-level string key in a `Value::Map` and convert it to a concrete Rust type `T`.
    pub fn get_typed<T: crate::traits::ConfluidValue>(
        &self,
        key: &str,
    ) -> Result<T, ConfluidError> {
        let map = self.as_map().ok_or_else(|| {
            ConfluidError::config("expected a mapping document to read key from", None)
        })?;
        let val = map
            .get_str(key)
            .ok_or_else(|| {
                ConfluidError::config(format!("key {key:?} not found in document"), None)
            })?
            .clone();
        T::from_confluid_field(
            val,
            "<document>",
            key,
            &crate::validation::FieldConstraints::default(),
            ValidationMode::Strict,
            None,
        )
    }

    /// Convert this `Value` directly into a concrete Rust type `T`.
    pub fn into_typed<T: crate::traits::ConfluidValue>(self) -> Result<T, ConfluidError> {
        T::from_confluid_field(
            self,
            "<root>",
            "<value>",
            &crate::validation::FieldConstraints::default(),
            ValidationMode::Strict,
            None,
        )
    }

    /// Short human-readable string for contest reports (`ConfigurationReport`).
    pub fn short_display(&self) -> String {
        match self {
            Self::Null => "null".to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Float(fl) => {
                let s = fl.to_string();
                if s.contains('.') || s.contains('e') || s.contains('E') {
                    s
                } else {
                    format!("{s}.0")
                }
            }
            Self::Str(s) => format!("{s:?}"),
            Self::Seq(items) => format!("[..{} items]", items.len()),
            Self::Map(m) => format!("{{..{} keys}}", m.len()),
            Self::Target(t) => {
                let g = t.read().unwrap_or_else(|e| e.into_inner());
                if g.partial {
                    format!("PartialClass({})", g.target)
                } else {
                    format!("Target({})", g.target)
                }
            }
            Self::Reference(r) => format!("Reference({})", r.path),
            Self::Scope(_) => "ScopeBlock(..)".to_string(),
            Self::Object(o) => format!("<{}>", o.short_name),
        }
    }

    /// Structural deep copy preserving shared `TargetMarker` pointer identity via `memo`.
    pub fn deep_copy_with_memo(&self, memo: &mut HashMap<usize, SharedTarget>) -> Self {
        match self {
            Self::Null => Self::Null,
            Self::Bool(b) => Self::Bool(*b),
            Self::Int(i) => Self::Int(*i),
            Self::Float(f) => Self::Float(*f),
            Self::Str(s) => Self::Str(s.clone()),
            Self::Seq(items) => {
                Self::Seq(items.iter().map(|v| v.deep_copy_with_memo(memo)).collect())
            }
            Self::Map(m) => {
                let mut out = IndexMap::with_capacity(m.len());
                for (k, v) in m {
                    out.insert(k.clone(), v.deep_copy_with_memo(memo));
                }
                Self::Map(out)
            }
            Self::Target(arc) => {
                let ptr = Arc::as_ptr(arc) as usize;
                if let Some(existing) = memo.get(&ptr) {
                    return Self::Target(existing.clone());
                }
                let guard = arc.read().unwrap_or_else(|e| e.into_inner());
                let copied = guard.deep_copy(memo);
                memo.insert(ptr, copied.clone());
                Self::Target(copied)
            }
            Self::Reference(r) => {
                let mut kw = IndexMap::with_capacity(r.kwargs.len());
                for (k, v) in &r.kwargs {
                    kw.insert(k.clone(), v.deep_copy_with_memo(memo));
                }
                Self::Reference(ReferenceMarker {
                    path: r.path.clone(),
                    kwargs: kw,
                    yaml_loc: r.yaml_loc.clone(),
                })
            }
            Self::Scope(s) => Self::Scope(ScopeBlock {
                dims: s.dims.clone(),
                negate: s.negate,
                contents: Box::new(s.contents.deep_copy_with_memo(memo)),
                yaml_loc: s.yaml_loc.clone(),
            }),
            Self::Object(o) => Self::Object(o.clone()),
        }
    }
}
