//! Core traits (`Configurable`, `ConfluidValue`, `IntoConfluidOutcome`), metadata descriptors
//! (`Marks`, `SlotSpec`, `InputSpec`, `OutputSpec`), and typed DI handles (`Shared<T>`,
//! `SharedTrait<dyn Tr>`, `Partial<T>`).

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use indexmap::IndexMap;
use loggair::get_logger;
use serde_json::{json, Value as JsonValue};

use crate::error::{ConfluidError, YamlLoc};
use crate::fluid::{
    DynConfigurable, MapKey, ObjectCell, SharedObject, SharedTarget, TargetMarker, Value,
};
use crate::validation::{get_policy, FieldConstraints, ValidationMode};

/// Closed broadcast acceptance policy on a configurable target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BroadcastPolicy {
    /// Accept broadcasts for all declared slots (and arbitrary keys if `accepts_var_kwargs`).
    #[default]
    All,
    /// Opt out of bare/`*`/`**` broadcasts; explicit addressed kwargs still apply.
    None,
    /// Accept broadcasts only on declared slots (even when `#[confluid(extra_kwargs)]` is present).
    Declared,
}

/// Static registration marks declared via `#[configurable(...)]`.
#[derive(Debug, Clone)]
pub struct Marks {
    /// Registered short name (`"Adam"`).
    pub name: &'static str,
    /// Rust `module_path!()` (`"my_crate::optim"`).
    pub module: &'static str,
    /// Source file path (`file!()`).
    pub file: &'static str,
    /// Source 1-based line (`line!()`).
    pub line: u32,
    /// Derived or explicit category (`"classification_model"`).
    pub category: Option<&'static str>,
    /// Presentation grouping (`"fft/torch"`).
    pub group: Option<&'static str>,
    /// Orthogonal task axis.
    pub task: Option<&'static str>,
    /// Orthogonal role axis.
    pub role: Option<&'static str>,
    /// Engine/framework axis.
    pub framework: Option<&'static str>,
    /// Broadcast acceptance policy.
    pub broadcast: BroadcastPolicy,
    /// Refuse undeclared addressed attributes instead of warning.
    pub strict_attrs: bool,
    /// Re-execute on every `Partial::flow()` instead of caching (§24).
    pub random: bool,
    /// Constant target mark (mutually exclusive with `random`).
    pub constant: bool,
    /// Eager constructor mark.
    pub eager: bool,
    /// Whether declarative validation applies.
    pub validate: bool,
    /// Whether the target has a `#[confluid(extra_kwargs)]` catch-all map.
    pub accepts_var_kwargs: bool,
    /// Extra settable/broadcastable attribute names (`broadcast_attrs = [...]`).
    pub broadcast_attrs: &'static [&'static str],
    /// Extracted `///` docstring summary.
    pub description: Option<&'static str>,
}

impl Marks {
    /// Canonical dotted registry key (`module.Name`), always containing at least one `.` and never `<`.
    pub fn canonical_key(&self) -> String {
        let mod_clean = if self.module.is_empty() {
            "confluid".to_string()
        } else {
            self.module.replace("::", ".").replace(['<', '>'], "")
        };
        let name_clean = self.name.replace(['<', '>'], "");
        format!("{mod_clean}.{name_clean}")
    }
}

/// Shared JSON Schema accumulation state supporting finite `$defs` cycles (§29).
#[derive(Debug, Default)]
pub struct SchemaContext {
    /// Accumulated `$defs` definitions keyed by canonical definition name.
    pub defs: IndexMap<String, JsonValue>,
    /// Currently expanding definition names (prevents infinite recursion on self/mutual cycles).
    pub in_flight: BTreeSet<String>,
}

/// Compile-time metadata for a single configurable slot (struct field or function parameter).
#[derive(Clone)]
pub struct SlotSpec {
    /// Parameter / field name.
    pub name: &'static str,
    /// Rust / schema type label.
    pub type_label: &'static str,
    /// Whether the slot declares a default (`#[confluid(default = ...)]` or `#[confluid(default)]`).
    pub has_default: bool,
    /// Thunk returning the default value as a `confluid::Value`.
    pub default_value: Option<fn() -> Value>,
    /// Deferred slot (`Partial<T>` or `#[confluid(partial)]`).
    pub partial: bool,
    /// Mandatory slot (`#[confluid(mandatory)]`).
    pub mandatory: bool,
    /// Cascade-shielded slot (`#[confluid(no_broadcast)]`).
    pub no_broadcast: bool,
    /// Container classification (`Some("dict")` or `Some("list")`) for broadcast scanner routing.
    pub container_kind: Option<&'static str>,
    /// Extracted `///` field docstring.
    pub description: Option<&'static str>,
    /// Declarative numeric/length/pattern constraints.
    pub constraints: FieldConstraints,
    /// JSON Schema generator for this slot's Rust type.
    pub schema_fn: fn(&mut SchemaContext) -> JsonValue,
}

impl fmt::Debug for SlotSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotSpec")
            .field("name", &self.name)
            .field("type_label", &self.type_label)
            .field("has_default", &self.has_default)
            .field("partial", &self.partial)
            .field("mandatory", &self.mandatory)
            .field("no_broadcast", &self.no_broadcast)
            .finish()
    }
}

/// Public input slot descriptor returned by `input_specs`.
#[derive(Debug, Clone, PartialEq)]
pub struct InputSpec {
    /// Slot name.
    pub name: String,
    /// Type label.
    pub type_label: String,
    /// Whether the slot has a default value.
    pub has_default: bool,
    /// Evaluated default value, if available.
    pub default_value: Option<Value>,
    /// Whether the slot holds a deferred `Partial<T>`.
    pub partial: bool,
    /// Whether the slot is marked `mandatory`.
    pub mandatory: bool,
    /// Whether bare/`*`/`**` broadcasts are blocked on this slot.
    pub no_broadcast: bool,
    /// Optional docstring description.
    pub description: Option<String>,
}

impl From<&SlotSpec> for InputSpec {
    fn from(spec: &SlotSpec) -> Self {
        Self {
            name: spec.name.to_string(),
            type_label: spec.type_label.to_string(),
            has_default: spec.has_default,
            default_value: spec.default_value.map(|f| f()),
            partial: spec.partial,
            mandatory: spec.mandatory,
            no_broadcast: spec.no_broadcast,
            description: spec.description.map(str::to_string),
        }
    }
}

/// Public output descriptor registered via `#[output]` inside a `#[configurable] impl` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSpec {
    /// Method / property name.
    pub name: &'static str,
    /// Return type label.
    pub type_label: &'static str,
    /// Extracted `///` docstring.
    pub description: Option<&'static str>,
}

/// Trait implemented automatically by `#[configurable]` on structs.
pub trait Configurable: Sized + Send + Sync + 'static {
    /// Static registration marks for this struct.
    fn marks() -> Marks;
    /// Declared slots in field declaration order.
    fn slots() -> Vec<SlotSpec>;
    /// Construct from a mutable kwargs map (draining consumed keys).
    fn from_confluid_kwargs(
        kwargs: &mut IndexMap<String, Value>,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError>;
    /// Read a declared slot's value without invoking any `#[output]` method.
    fn get_slot(&self, name: &str) -> Option<Value>;
    /// Mutate a declared slot in place; returns `Ok(false)` when `name` is not a declared slot.
    fn set_slot(
        &mut self,
        name: &str,
        val: Value,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<bool, ConfluidError>;
    /// Borrow `#[confluid(extra_kwargs)]` map if present.
    fn extra_kwargs(&self) -> Option<&IndexMap<String, Value>>;
    /// Mutably borrow `#[confluid(extra_kwargs)]` map if present.
    fn extra_kwargs_mut(&mut self) -> Option<&mut IndexMap<String, Value>>;
    /// Post-order finalization hook (idempotent, zero-arg).
    fn solidify(&mut self) -> Result<(), ConfluidError>;
    /// Upcast `&Arc<RwLock<Self>>` to `Box<Arc<RwLock<dyn Trait>>>` for traits listed in `implements(...)`.
    fn cast_trait_arc(
        arc: &Arc<RwLock<Self>>,
        trait_type_id: TypeId,
    ) -> Option<Box<dyn Any + Send + Sync>>;
}

impl<T: Configurable> DynConfigurable for T {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn concrete_type_id(&self) -> TypeId {
        TypeId::of::<T>()
    }

    fn registered_name(&self) -> &'static str {
        T::marks().name
    }

    fn canonical_key(&self) -> String {
        crate::registry::global_registry()
            .key_for_type_id(TypeId::of::<T>())
            .unwrap_or_else(|| T::marks().canonical_key())
    }

    fn slot_names(&self) -> Vec<&'static str> {
        T::slots().into_iter().map(|s| s.name).collect()
    }

    fn get_slot_value(&self, name: &str) -> Option<Value> {
        self.get_slot(name)
    }

    fn set_slot_value(
        &mut self,
        name: &str,
        val: Value,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<bool, ConfluidError> {
        self.set_slot(name, val, mode, loc)
    }

    fn extra_kwargs_map(&self) -> Option<IndexMap<String, Value>> {
        self.extra_kwargs().cloned()
    }

    fn set_extra_kwarg(&mut self, name: String, val: Value) -> bool {
        if let Some(m) = self.extra_kwargs_mut() {
            m.insert(name, val);
            true
        } else {
            false
        }
    }

    fn run_solidify(&mut self) -> Result<(), ConfluidError> {
        self.solidify()
    }

    fn rebuild_boxed(
        &self,
        captured: &IndexMap<String, Value>,
        mode: ValidationMode,
    ) -> Result<Box<dyn Any>, ConfluidError> {
        let mut kw = captured.clone();
        for s in T::slots() {
            if let Some(v) = self.get_slot(s.name) {
                kw.insert(s.name.to_string(), v);
            }
        }
        if let Some(extra) = self.extra_kwargs() {
            for (k, v) in extra {
                kw.insert(k.clone(), v.clone());
            }
        }
        let rebuilt = T::from_confluid_kwargs(&mut kw, mode, None)?;
        Ok(Box::new(rebuilt))
    }

    fn debug_label(&self) -> String {
        T::marks().name.to_string()
    }
}

struct PinnedMeta {
    is_alive: Box<dyn Fn() -> bool + Send + Sync>,
    captured_kwargs: IndexMap<String, Value>,
    extra_attrs: IndexMap<String, Value>,
}

fn pinned_meta_table() -> &'static Mutex<HashMap<usize, PinnedMeta>> {
    static TABLE: OnceLock<Mutex<HashMap<usize, PinnedMeta>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Construct a `SharedObject` (`Arc<ObjectCell>`) backed by `arc: Arc<RwLock<T>>`.
///
/// Pins `Weak<RwLock<T>>` in the metadata table (§16) so heap addresses cannot be recycled while
/// metadata is associated with `raw_ptr`.
pub fn make_shared_object<T: Configurable>(
    arc: Arc<RwLock<T>>,
    captured: IndexMap<String, Value>,
    extra: IndexMap<String, Value>,
) -> SharedObject {
    let raw_ptr = Arc::as_ptr(&arc) as usize;
    let weak: Weak<RwLock<T>> = Arc::downgrade(&arc);
    {
        let mut table = pinned_meta_table()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        table.retain(|_, entry| (entry.is_alive)());
        table.insert(
            raw_ptr,
            PinnedMeta {
                is_alive: Box::new(move || weak.strong_count() > 0),
                captured_kwargs: captured.clone(),
                extra_attrs: extra.clone(),
            },
        );
    }
    let marks = T::marks();
    let reg_key = crate::registry::global_registry()
        .key_for_type_id(TypeId::of::<T>())
        .unwrap_or_else(|| marks.canonical_key());
    let dyn_instance: Arc<RwLock<dyn DynConfigurable>> = arc.clone();
    let caster_arc = arc.clone();
    Arc::new(ObjectCell {
        type_id: TypeId::of::<T>(),
        raw_ptr,
        registry_key: reg_key,
        short_name: marks.name.to_string(),
        instance: dyn_instance,
        concrete_arc: Box::new(arc),
        captured_kwargs: RwLock::new(captured),
        extra_attrs: RwLock::new(extra),
        trait_caster: Some(Box::new(move |tid| T::cast_trait_arc(&caster_arc, tid))),
    })
}

/// Wrap an existing `Shared<T>` (`Arc<RwLock<T>>`) into a `SharedObject` sharing the exact same
/// `RwLock<T>` allocation and recovering any captured kwargs/extras.
pub fn shared_to_object<T: Configurable>(arc: &Arc<RwLock<T>>) -> SharedObject {
    let raw_ptr = Arc::as_ptr(arc) as usize;
    let (captured, extra) = {
        let mut table = pinned_meta_table()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        table.retain(|_, entry| (entry.is_alive)());
        if let Some(meta) = table.get(&raw_ptr) {
            (meta.captured_kwargs.clone(), meta.extra_attrs.clone())
        } else {
            (IndexMap::new(), IndexMap::new())
        }
    };
    let marks = T::marks();
    let reg_key = crate::registry::global_registry()
        .key_for_type_id(TypeId::of::<T>())
        .unwrap_or_else(|| marks.canonical_key());
    let dyn_instance: Arc<RwLock<dyn DynConfigurable>> = arc.clone();
    let caster_arc = arc.clone();
    Arc::new(ObjectCell {
        type_id: TypeId::of::<T>(),
        raw_ptr,
        registry_key: reg_key,
        short_name: marks.name.to_string(),
        instance: dyn_instance,
        concrete_arc: Box::new(arc.clone()),
        captured_kwargs: RwLock::new(captured),
        extra_attrs: RwLock::new(extra),
        trait_caster: Some(Box::new(move |tid| T::cast_trait_arc(&caster_arc, tid))),
    })
}

/// Sync updated `extra_attrs` back to the pinned metadata table so `Shared<T>` round-trips them.
pub(crate) fn sync_pinned_extra(obj: &ObjectCell) {
    let mut table = pinned_meta_table()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(meta) = table.get_mut(&obj.raw_ptr) {
        meta.captured_kwargs = obj
            .captured_kwargs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        meta.extra_attrs = obj
            .extra_attrs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
    }
}

/// Shared reference-counted handle to a concrete `Configurable` struct (`Arc<RwLock<T>>`).
///
/// Preserves graph pointer identity for `${ref:}` / `!ref:` and mutates in place under `configure()`.
pub type Shared<T> = Arc<RwLock<T>>;

/// Wrap a concrete `T` into `Shared<T>`.
#[inline]
pub fn new_shared<T>(value: T) -> Shared<T> {
    Arc::new(RwLock::new(value))
}

/// Shared reference-counted handle to a trait object (`dyn MyTrait`), backed by a `#[configurable]`
/// concrete struct declaring `implements(MyTrait)`.
///
/// Dereferences directly to `Arc<RwLock<Tr>>` while retaining the concrete `SharedObject` handle so
/// `dump()` and `configure()` inspect and mutate the underlying concrete struct in place.
pub struct SharedTrait<Tr: ?Sized> {
    inner: Arc<RwLock<Tr>>,
    object: SharedObject,
}

impl<Tr: ?Sized> Clone for SharedTrait<Tr> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            object: self.object.clone(),
        }
    }
}

impl<Tr: ?Sized> fmt::Debug for SharedTrait<Tr> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SharedTrait({})", self.object.short_name)
    }
}

impl<Tr: ?Sized> Deref for SharedTrait<Tr> {
    type Target = Arc<RwLock<Tr>>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<Tr: ?Sized + Send + Sync + 'static> SharedTrait<Tr> {
    /// Construct from a `SharedObject` whose concrete struct declared `implements(...)` for `Tr`.
    pub fn from_object(obj: SharedObject, loc: Option<&YamlLoc>) -> Result<Self, ConfluidError> {
        let tid = TypeId::of::<Tr>();
        let Some(ref caster) = obj.trait_caster else {
            return Err(ConfluidError::construction(
                format!(
                    "target '{}' does not declare `implements(...)` for '{}'",
                    obj.short_name,
                    std::any::type_name::<Tr>()
                ),
                loc,
            ));
        };
        let Some(boxed) = caster(tid) else {
            return Err(ConfluidError::construction(
                format!(
                    "target '{}' does not implement '{}' (add `implements(...)` on #[configurable])",
                    obj.short_name,
                    std::any::type_name::<Tr>()
                ),
                loc,
            ));
        };
        let arc = *boxed.downcast::<Arc<RwLock<Tr>>>().map_err(|_| {
            ConfluidError::construction(
                format!(
                    "internal trait upcast type mismatch for '{}'",
                    std::any::type_name::<Tr>()
                ),
                loc,
            )
        })?;
        Ok(Self {
            inner: arc,
            object: obj,
        })
    }

    /// Construct directly from a concrete `Shared<C>` when `C` declared `implements(...)` for `Tr`.
    pub fn from_shared<C: Configurable>(concrete: &Shared<C>) -> Result<Self, ConfluidError> {
        let obj = shared_to_object(concrete);
        Self::from_object(obj, None)
    }

    /// Underlying type-erased `SharedObject`.
    pub fn object(&self) -> &SharedObject {
        &self.object
    }

    /// True if `self` and `other` point to the exact same heap instance.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.object.raw_ptr == other.object.raw_ptr
    }
}

#[derive(Clone, Debug)]
enum PartialSource {
    Marker(SharedTarget),
    Preset(Value),
}

/// Deferred factory handle (`Partial[T]` in Python Confluid).
///
/// Holds a settled `TargetMarker` (`partial == true`) without constructing it during `load()`.
/// Calling [`Partial::flow`] or [`Partial::flow_with`] materializes `T` on demand, caching per
/// `(marker_identity, runtime_kwargs)` unless `marks.random == true` (§24).
pub struct Partial<T> {
    source: PartialSource,
    _phantom: PhantomData<fn() -> T>,
}

impl<T> Clone for Partial<T> {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            _phantom: PhantomData,
        }
    }
}

impl<T> fmt::Debug for Partial<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            PartialSource::Marker(m) => {
                let g = m.read().unwrap_or_else(|e| e.into_inner());
                write!(f, "Partial({})", g.target)
            }
            PartialSource::Preset(v) => write!(f, "Partial::Preset({})", v.short_display()),
        }
    }
}

impl<T: ConfluidValue> Partial<T> {
    /// Wrap a `SharedTarget` marker as a deferred `Partial<T>`, ensuring `partial == true`.
    pub fn from_marker(marker: SharedTarget) -> Self {
        {
            let mut g = marker.write().unwrap_or_else(|e| e.into_inner());
            if !g.partial {
                let logger = get_logger("confluid.engine");
                loggair::debug!(
                    logger,
                    "promoting Target '{}' to PartialClass for deferred Partial slot",
                    g.target
                );
                g.partial = true;
            }
        }
        Self {
            source: PartialSource::Marker(marker),
            _phantom: PhantomData,
        }
    }

    /// Create a `Partial<T>` naming `target` with empty initial kwargs (`PartialClass(target)`).
    pub fn named(target: impl Into<String>) -> Self {
        let m = Arc::new(RwLock::new(TargetMarker::new_partial(target)));
        Self {
            source: PartialSource::Marker(m),
            _phantom: PhantomData,
        }
    }

    /// Create a `Partial<T>` from an already-constructed `T`.
    pub fn from_ready(val: &T) -> Self {
        Self {
            source: PartialSource::Preset(val.to_confluid_value()),
            _phantom: PhantomData,
        }
    }

    /// Underlying `SharedTarget` marker if backed by a marker.
    pub fn marker(&self) -> Option<&SharedTarget> {
        match &self.source {
            PartialSource::Marker(m) => Some(m),
            PartialSource::Preset(_) => None,
        }
    }

    /// Target name if backed by a `TargetMarker`.
    pub fn target_name(&self) -> Option<String> {
        self.marker()
            .map(|m| m.read().unwrap_or_else(|e| e.into_inner()).target.clone())
    }

    /// Materialize `T` with no extra runtime kwargs.
    pub fn flow(&self) -> Result<T, ConfluidError> {
        self.flow_with(IndexMap::new())
    }

    /// Materialize `T` with runtime keyword arguments merged over the deferred marker's kwargs.
    pub fn flow_with(&self, runtime_kwargs: IndexMap<String, Value>) -> Result<T, ConfluidError> {
        let mode = get_policy()?.init;
        match &self.source {
            PartialSource::Marker(m) => {
                let loc = m.read().unwrap_or_else(|e| e.into_inner()).yaml_loc.clone();
                let built = crate::engine::flow_partial_marker(m, &runtime_kwargs)?;
                T::from_confluid_field(
                    built,
                    "Partial",
                    "flow",
                    &FieldConstraints::default(),
                    mode,
                    loc.as_ref(),
                )
            }
            PartialSource::Preset(v) => T::from_confluid_field(
                v.clone(),
                "Partial",
                "flow",
                &FieldConstraints::default(),
                mode,
                None,
            ),
        }
    }
}

/// Bidirectional conversion + validation + JSON Schema projection between Rust types and `Value`.
pub trait ConfluidValue: Sized + Send + Sync + 'static {
    /// Human-readable type label.
    fn type_label() -> &'static str;
    /// Container classification (`Some("dict")` or `Some("list")`) for broadcast routing.
    fn container_kind() -> Option<&'static str> {
        None
    }
    /// Project `&self` into a `confluid::Value` without invoking `#[output]` getters.
    fn to_confluid_value(&self) -> Value;
    /// Convert and validate a `confluid::Value` into `Self` (applying §28 accepted-string coercion).
    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError>;
    /// Emit a JSON Schema Draft 2020-12 subschema for `Self`.
    fn json_schema(ctx: &mut SchemaContext) -> JsonValue;
}

/// Return-type adapter for `#[configurable] fn` builder functions, supporting both `-> T` and
/// `-> Result<T, ConfluidError>`.
pub trait IntoConfluidOutcome {
    /// Convert function return value into `Result<Value, ConfluidError>`.
    fn into_confluid_outcome(self) -> Result<Value, ConfluidError>;
}

impl<T: ConfluidValue> IntoConfluidOutcome for T {
    fn into_confluid_outcome(self) -> Result<Value, ConfluidError> {
        Ok(self.to_confluid_value())
    }
}

impl<T: ConfluidValue> IntoConfluidOutcome for Result<T, ConfluidError> {
    fn into_confluid_outcome(self) -> Result<Value, ConfluidError> {
        self.map(|v| v.to_confluid_value())
    }
}

// ---- Scalar ConfluidValue implementations ----------------------------------

impl ConfluidValue for () {
    fn type_label() -> &'static str {
        "null"
    }

    fn to_confluid_value(&self) -> Value {
        Value::Null
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        _constraints: &FieldConstraints,
        _mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match val {
            Value::Null => Ok(()),
            other => Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected null, got {}",
                    other.short_display()
                ),
                loc,
            )),
        }
    }

    fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
        json!({"type": "null"})
    }
}

impl ConfluidValue for Value {
    fn type_label() -> &'static str {
        "Any"
    }

    fn to_confluid_value(&self) -> Value {
        self.clone()
    }

    fn from_confluid_field(
        val: Value,
        _target: &str,
        _field: &str,
        _constraints: &FieldConstraints,
        _mode: ValidationMode,
        _loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        Ok(val)
    }

    fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
        json!({})
    }
}

fn parse_accepted_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" | "t" | "y" => Some(true),
        "false" | "0" | "no" | "off" | "f" | "n" => Some(false),
        _ => None,
    }
}

impl ConfluidValue for bool {
    fn type_label() -> &'static str {
        "bool"
    }

    fn to_confluid_value(&self) -> Value {
        Value::Bool(*self)
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        _constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match val {
            Value::Bool(b) => Ok(b),
            Value::Str(ref s) if mode != ValidationMode::Off => {
                parse_accepted_bool(s).ok_or_else(|| {
                    ConfluidError::construction(
                        format!("{target}.{field}: expected bool, got {s:?}"),
                        loc,
                    )
                })
            }
            other => Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected bool, got {}",
                    other.short_display()
                ),
                loc,
            )),
        }
    }

    fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
        json!({"type": "boolean"})
    }
}

macro_rules! impl_int_value {
    ($($ty:ty => $label:literal),+ $(,)?) => {
        $(
            impl ConfluidValue for $ty {
                fn type_label() -> &'static str {
                    $label
                }

                fn to_confluid_value(&self) -> Value {
                    Value::Int(*self as i64)
                }

                fn from_confluid_field(
                    val: Value,
                    target: &str,
                    field: &str,
                    constraints: &FieldConstraints,
                    mode: ValidationMode,
                    loc: Option<&YamlLoc>,
                ) -> Result<Self, ConfluidError> {
                    let parsed_i128: i128 = match val {
                        Value::Int(i) => i128::from(i),
                        Value::Str(ref s) if mode != ValidationMode::Off => {
                            s.trim().parse::<i128>().map_err(|_| {
                                ConfluidError::construction(
                                    format!("{target}.{field}: expected integer ({}), got {s:?}", $label),
                                    loc,
                                )
                            })?
                        }
                        other => {
                            return Err(ConfluidError::construction(
                                format!(
                                    "{target}.{field}: expected integer ({}), got {}",
                                    $label,
                                    other.short_display()
                                ),
                                loc,
                            ));
                        }
                    };
                    let out = <$ty>::try_from(parsed_i128).map_err(|_| {
                        ConfluidError::construction(
                            format!("{target}.{field}: integer {parsed_i128} out of range for {}", $label),
                            loc,
                        )
                    })?;
                    constraints.check_number(out as f64, target, field, mode, loc)?;
                    Ok(out)
                }

                fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
                    json!({"type": "integer"})
                }
            }
        )+
    };
}

impl_int_value!(
    i8 => "i8",
    i16 => "i16",
    i32 => "i32",
    i64 => "i64",
    isize => "isize",
    u8 => "u8",
    u16 => "u16",
    u32 => "u32",
    u64 => "u64",
    usize => "usize",
);

macro_rules! impl_float_value {
    ($($ty:ty => $label:literal),+ $(,)?) => {
        $(
            impl ConfluidValue for $ty {
                fn type_label() -> &'static str {
                    $label
                }

                fn to_confluid_value(&self) -> Value {
                    Value::Float(f64::from(*self))
                }

                fn from_confluid_field(
                    val: Value,
                    target: &str,
                    field: &str,
                    constraints: &FieldConstraints,
                    mode: ValidationMode,
                    loc: Option<&YamlLoc>,
                ) -> Result<Self, ConfluidError> {
                    let f: f64 = match val {
                        Value::Float(fl) => fl,
                        Value::Int(i) => i as f64,
                        Value::Str(ref s) if mode != ValidationMode::Off => {
                            s.trim().parse::<f64>().map_err(|_| {
                                ConfluidError::construction(
                                    format!("{target}.{field}: expected float ({}), got {s:?}", $label),
                                    loc,
                                )
                            })?
                        }
                        other => {
                            return Err(ConfluidError::construction(
                                format!(
                                    "{target}.{field}: expected float ({}), got {}",
                                    $label,
                                    other.short_display()
                                ),
                                loc,
                            ));
                        }
                    };
                    constraints.check_number(f, target, field, mode, loc)?;
                    Ok(f as $ty)
                }

                fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
                    json!({"type": "number"})
                }
            }
        )+
    };
}

impl_float_value!(f32 => "f32", f64 => "f64");

impl ConfluidValue for String {
    fn type_label() -> &'static str {
        "String"
    }

    fn to_confluid_value(&self) -> Value {
        Value::Str(self.clone())
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match val {
            Value::Str(s) => {
                constraints.check_len_and_pattern(
                    s.chars().count(),
                    Some(&s),
                    target,
                    field,
                    mode,
                    loc,
                )?;
                Ok(s)
            }
            other => Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected string, got {}",
                    other.short_display()
                ),
                loc,
            )),
        }
    }

    fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
        json!({"type": "string"})
    }
}

impl ConfluidValue for PathBuf {
    fn type_label() -> &'static str {
        "PathBuf"
    }

    fn to_confluid_value(&self) -> Value {
        Value::Str(self.to_string_lossy().into_owned())
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let s = String::from_confluid_field(val, target, field, constraints, mode, loc)?;
        Ok(PathBuf::from(s))
    }

    fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
        json!({"type": "string", "format": "path"})
    }
}

// ---- Option, Containers, Tuples, Maps --------------------------------------

impl<T: ConfluidValue> ConfluidValue for Option<T> {
    fn type_label() -> &'static str {
        "Option"
    }

    fn container_kind() -> Option<&'static str> {
        T::container_kind()
    }

    fn to_confluid_value(&self) -> Value {
        match self {
            Some(v) => v.to_confluid_value(),
            None => Value::Null,
        }
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match val {
            Value::Null => Ok(None),
            other => T::from_confluid_field(other, target, field, constraints, mode, loc).map(Some),
        }
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        let inner = T::json_schema(ctx);
        json!({"anyOf": [inner, {"type": "null"}]})
    }
}

/// Element-level numeric constraint propagation (§29: range marks on an outer container relocate to numeric elements).
fn element_constraints(outer: &FieldConstraints) -> FieldConstraints {
    FieldConstraints {
        ge: outer.ge,
        le: outer.le,
        gt: outer.gt,
        lt: outer.lt,
        min_len: None,
        max_len: None,
        pattern: outer.pattern,
    }
}

impl<T: ConfluidValue> ConfluidValue for Vec<T> {
    fn type_label() -> &'static str {
        "Vec"
    }

    fn container_kind() -> Option<&'static str> {
        Some("list")
    }

    fn to_confluid_value(&self) -> Value {
        Value::Seq(self.iter().map(ConfluidValue::to_confluid_value).collect())
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let Value::Seq(items) = val else {
            return Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected sequence, got {}",
                    val.short_display()
                ),
                loc,
            ));
        };
        constraints.check_len_and_pattern(items.len(), None, target, field, mode, loc)?;
        let elem_c = element_constraints(constraints);
        let mut out = Vec::with_capacity(items.len());
        for (idx, item) in items.into_iter().enumerate() {
            let sub_field = format!("{field}[{idx}]");
            out.push(T::from_confluid_field(
                item, target, &sub_field, &elem_c, mode, loc,
            )?);
        }
        Ok(out)
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        let items = T::json_schema(ctx);
        json!({"type": "array", "items": items})
    }
}

impl<T: ConfluidValue + Ord> ConfluidValue for BTreeSet<T> {
    fn type_label() -> &'static str {
        "BTreeSet"
    }

    fn container_kind() -> Option<&'static str> {
        Some("list")
    }

    fn to_confluid_value(&self) -> Value {
        Value::Seq(self.iter().map(ConfluidValue::to_confluid_value).collect())
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        // §28: sets do not coerce accepted strings into numbers/bools.
        let v = Vec::<T>::from_confluid_field(
            val,
            target,
            field,
            constraints,
            ValidationMode::Off,
            loc,
        )?;
        let _ = mode;
        Ok(v.into_iter().collect())
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        let items = T::json_schema(ctx);
        json!({"type": "array", "uniqueItems": true, "items": items})
    }
}

impl<T: ConfluidValue + Eq + Hash> ConfluidValue for HashSet<T> {
    fn type_label() -> &'static str {
        "HashSet"
    }

    fn container_kind() -> Option<&'static str> {
        Some("list")
    }

    fn to_confluid_value(&self) -> Value {
        Value::Seq(self.iter().map(ConfluidValue::to_confluid_value).collect())
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let v = Vec::<T>::from_confluid_field(
            val,
            target,
            field,
            constraints,
            ValidationMode::Off,
            loc,
        )?;
        let _ = mode;
        Ok(v.into_iter().collect())
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        let items = T::json_schema(ctx);
        json!({"type": "array", "uniqueItems": true, "items": items})
    }
}

impl<A: ConfluidValue, B: ConfluidValue> ConfluidValue for (A, B) {
    fn type_label() -> &'static str {
        "tuple"
    }

    fn container_kind() -> Option<&'static str> {
        Some("list")
    }

    fn to_confluid_value(&self) -> Value {
        Value::Seq(vec![self.0.to_confluid_value(), self.1.to_confluid_value()])
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let Value::Seq(mut items) = val else {
            return Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected 2-element sequence, got {}",
                    val.short_display()
                ),
                loc,
            ));
        };
        if items.len() != 2 {
            return Err(ConfluidError::construction(
                format!("{target}.{field}: expected 2 elements, got {}", items.len()),
                loc,
            ));
        }
        let elem_c = element_constraints(constraints);
        let b_raw = items.pop().expect("len == 2");
        let a_raw = items.pop().expect("len == 2");
        let a = A::from_confluid_field(a_raw, target, &format!("{field}[0]"), &elem_c, mode, loc)?;
        let b = B::from_confluid_field(b_raw, target, &format!("{field}[1]"), &elem_c, mode, loc)?;
        Ok((a, b))
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        let s0 = A::json_schema(ctx);
        let s1 = B::json_schema(ctx);
        json!({
            "type": "array",
            "prefixItems": [s0, s1],
            "minItems": 2,
            "maxItems": 2
        })
    }
}

impl<A: ConfluidValue, B: ConfluidValue, C: ConfluidValue> ConfluidValue for (A, B, C) {
    fn type_label() -> &'static str {
        "tuple"
    }

    fn container_kind() -> Option<&'static str> {
        Some("list")
    }

    fn to_confluid_value(&self) -> Value {
        Value::Seq(vec![
            self.0.to_confluid_value(),
            self.1.to_confluid_value(),
            self.2.to_confluid_value(),
        ])
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let Value::Seq(mut items) = val else {
            return Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected 3-element sequence, got {}",
                    val.short_display()
                ),
                loc,
            ));
        };
        if items.len() != 3 {
            return Err(ConfluidError::construction(
                format!("{target}.{field}: expected 3 elements, got {}", items.len()),
                loc,
            ));
        }
        let elem_c = element_constraints(constraints);
        let c_raw = items.pop().expect("len == 3");
        let b_raw = items.pop().expect("len == 3");
        let a_raw = items.pop().expect("len == 3");
        let a = A::from_confluid_field(a_raw, target, &format!("{field}[0]"), &elem_c, mode, loc)?;
        let b = B::from_confluid_field(b_raw, target, &format!("{field}[1]"), &elem_c, mode, loc)?;
        let c = C::from_confluid_field(c_raw, target, &format!("{field}[2]"), &elem_c, mode, loc)?;
        Ok((a, b, c))
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        let s0 = A::json_schema(ctx);
        let s1 = B::json_schema(ctx);
        let s2 = C::json_schema(ctx);
        json!({
            "type": "array",
            "prefixItems": [s0, s1, s2],
            "minItems": 3,
            "maxItems": 3
        })
    }
}

/// Key conversion trait for map keys (`String`, `i64`, `i32`, `usize`, `MapKey`).
pub trait ConfluidMapKey: Sized + Send + Sync + 'static {
    /// Convert to `MapKey`.
    fn to_map_key(&self) -> MapKey;
    /// Parse from `MapKey` (respecting §28 accepted-string key coercion when `mode != Off`).
    fn from_map_key(
        key: MapKey,
        target: &str,
        field: &str,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError>;
}

impl ConfluidMapKey for String {
    fn to_map_key(&self) -> MapKey {
        MapKey::Str(self.clone())
    }

    fn from_map_key(
        key: MapKey,
        target: &str,
        field: &str,
        _mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match key {
            MapKey::Str(s) => Ok(s),
            MapKey::Int(i) => Err(ConfluidError::construction(
                format!("{target}.{field}: expected string map key, got integer {i}"),
                loc,
            )),
        }
    }
}

impl ConfluidMapKey for MapKey {
    fn to_map_key(&self) -> MapKey {
        self.clone()
    }

    fn from_map_key(
        key: MapKey,
        _target: &str,
        _field: &str,
        _mode: ValidationMode,
        _loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        Ok(key)
    }
}

macro_rules! impl_int_map_key {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ConfluidMapKey for $ty {
                fn to_map_key(&self) -> MapKey {
                    MapKey::Int(*self as i64)
                }

                fn from_map_key(
                    key: MapKey,
                    target: &str,
                    field: &str,
                    mode: ValidationMode,
                    loc: Option<&YamlLoc>,
                ) -> Result<Self, ConfluidError> {
                    let v = match key {
                        MapKey::Int(i) => Value::Int(i),
                        MapKey::Str(s) => Value::Str(s),
                    };
                    <$ty as ConfluidValue>::from_confluid_field(
                        v,
                        target,
                        field,
                        &FieldConstraints::default(),
                        mode,
                        loc,
                    )
                }
            }
        )+
    };
}

impl_int_map_key!(i32, i64, isize, u32, u64, usize);

impl<K, V> ConfluidValue for IndexMap<K, V>
where
    K: ConfluidMapKey + Eq + Hash,
    V: ConfluidValue,
{
    fn type_label() -> &'static str {
        "IndexMap"
    }

    fn container_kind() -> Option<&'static str> {
        Some("dict")
    }

    fn to_confluid_value(&self) -> Value {
        let mut out = IndexMap::with_capacity(self.len());
        for (k, v) in self {
            out.insert(k.to_map_key(), v.to_confluid_value());
        }
        Value::Map(out)
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let Value::Map(entries) = val else {
            return Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected mapping, got {}",
                    val.short_display()
                ),
                loc,
            ));
        };
        constraints.check_len_and_pattern(entries.len(), None, target, field, mode, loc)?;
        let elem_c = element_constraints(constraints);
        let mut out = IndexMap::with_capacity(entries.len());
        for (raw_k, raw_v) in entries {
            let sub = format!("{field}.{raw_k}");
            let k = K::from_map_key(raw_k, target, &sub, mode, loc)?;
            let v = V::from_confluid_field(raw_v, target, &sub, &elem_c, mode, loc)?;
            out.insert(k, v);
        }
        Ok(out)
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        let val_schema = V::json_schema(ctx);
        json!({"type": "object", "additionalProperties": val_schema})
    }
}

impl<K, V> ConfluidValue for HashMap<K, V>
where
    K: ConfluidMapKey + Eq + Hash,
    V: ConfluidValue,
{
    fn type_label() -> &'static str {
        "HashMap"
    }

    fn container_kind() -> Option<&'static str> {
        Some("dict")
    }

    fn to_confluid_value(&self) -> Value {
        let mut out = IndexMap::with_capacity(self.len());
        for (k, v) in self {
            out.insert(k.to_map_key(), v.to_confluid_value());
        }
        Value::Map(out)
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let idx =
            IndexMap::<K, V>::from_confluid_field(val, target, field, constraints, mode, loc)?;
        Ok(idx.into_iter().collect())
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        IndexMap::<K, V>::json_schema(ctx)
    }
}

impl<K, V> ConfluidValue for BTreeMap<K, V>
where
    K: ConfluidMapKey + Ord + Hash,
    V: ConfluidValue,
{
    fn type_label() -> &'static str {
        "BTreeMap"
    }

    fn container_kind() -> Option<&'static str> {
        Some("dict")
    }

    fn to_confluid_value(&self) -> Value {
        let mut out = IndexMap::with_capacity(self.len());
        for (k, v) in self {
            out.insert(k.to_map_key(), v.to_confluid_value());
        }
        Value::Map(out)
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let idx =
            IndexMap::<K, V>::from_confluid_field(val, target, field, constraints, mode, loc)?;
        Ok(idx.into_iter().collect())
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        IndexMap::<K, V>::json_schema(ctx)
    }
}

// ---- Configurable, Shared<T>, SharedTrait<dyn Tr>, Partial<T> --------------

fn value_to_object_cell(
    val: Value,
    expected_label: &str,
    field: &str,
    loc: Option<&YamlLoc>,
) -> Result<SharedObject, ConfluidError> {
    match val {
        Value::Object(obj) => Ok(obj),
        Value::Target(marker) => {
            let built = crate::engine::instantiate_target_marker(&marker)?;
            match built {
                Value::Object(obj) => Ok(obj),
                other => Err(ConfluidError::construction(
                    format!(
                        "{field}: expected configurable object '{expected_label}', got {}",
                        other.short_display()
                    ),
                    loc,
                )),
            }
        }
        other => Err(ConfluidError::construction(
            format!(
                "{field}: expected '{expected_label}', got {}",
                other.short_display()
            ),
            loc,
        )),
    }
}

impl<T: Configurable> ConfluidValue for T {
    fn type_label() -> &'static str {
        T::marks().name
    }

    fn to_confluid_value(&self) -> Value {
        let mut kw = IndexMap::new();
        for s in T::slots() {
            if let Some(v) = self.get_slot(s.name) {
                kw.insert(s.name.to_string(), v);
            }
        }
        if let Some(extra) = self.extra_kwargs() {
            for (k, v) in extra {
                kw.insert(k.clone(), v.clone());
            }
        }
        let reg_key = crate::registry::global_registry()
            .public_key_for_type_id(TypeId::of::<T>())
            .unwrap_or_else(|| T::marks().name.to_string());
        let mut m = TargetMarker::new_target(reg_key);
        m.kwargs = kw;
        Value::Target(Arc::new(RwLock::new(m)))
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        _constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match val {
            Value::Object(obj) => {
                if obj.type_id != TypeId::of::<T>() {
                    return Err(ConfluidError::construction(
                        format!(
                            "{target}.{field}: expected '{}', got '{}'",
                            T::marks().name,
                            obj.short_name
                        ),
                        loc,
                    ));
                }
                let captured = obj
                    .captured_kwargs
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let inst = obj.instance.read().unwrap_or_else(|e| e.into_inner());
                let any_box = inst.rebuild_boxed(&captured, mode)?;
                any_box.downcast::<T>().map(|b| *b).map_err(|_| {
                    ConfluidError::construction(
                        format!("{target}.{field}: failed downcasting '{}'", T::marks().name),
                        loc,
                    )
                })
            }
            Value::Target(marker) => {
                let obj = value_to_object_cell(Value::Target(marker), T::marks().name, field, loc)?;
                Self::from_confluid_field(
                    Value::Object(obj),
                    target,
                    field,
                    _constraints,
                    mode,
                    loc,
                )
            }
            Value::Map(map) => {
                let mut kw = IndexMap::with_capacity(map.len());
                for (k, v) in map {
                    kw.insert(k.to_key_string(), v);
                }
                let mut inst = T::from_confluid_kwargs(&mut kw, mode, loc)?;
                if !kw.is_empty() && T::marks().strict_attrs {
                    let bad = kw.keys().next().cloned().unwrap_or_default();
                    return Err(ConfluidError::construction(
                        format!(
                            "unknown attribute '{bad}' on strict target '{}'",
                            T::marks().name
                        ),
                        loc,
                    ));
                }
                inst.solidify()?;
                Ok(inst)
            }
            other => Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected '{}', got {}",
                    T::marks().name,
                    other.short_display()
                ),
                loc,
            )),
        }
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        crate::schema::build_struct_ref_schema::<T>(ctx)
    }
}

impl<T: Configurable> ConfluidValue for Arc<RwLock<T>> {
    fn type_label() -> &'static str {
        T::marks().name
    }

    fn to_confluid_value(&self) -> Value {
        Value::Object(shared_to_object(self))
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        constraints: &FieldConstraints,
        mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match val {
            Value::Object(obj) => {
                if obj.type_id != TypeId::of::<T>() {
                    return Err(ConfluidError::construction(
                        format!(
                            "{target}.{field}: expected '{}', got '{}'",
                            T::marks().name,
                            obj.short_name
                        ),
                        loc,
                    ));
                }
                obj.concrete_arc
                    .downcast_ref::<Arc<RwLock<T>>>()
                    .cloned()
                    .ok_or_else(|| {
                        ConfluidError::construction(
                            format!(
                                "{target}.{field}: concrete Arc mismatch for '{}'",
                                T::marks().name
                            ),
                            loc,
                        )
                    })
            }
            Value::Target(_) => {
                let obj = value_to_object_cell(val, T::marks().name, field, loc)?;
                Self::from_confluid_field(Value::Object(obj), target, field, constraints, mode, loc)
            }
            Value::Map(_) => {
                let built = T::from_confluid_field(val, target, field, constraints, mode, loc)?;
                Ok(Arc::new(RwLock::new(built)))
            }
            other => Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected Shared<{}>, got {}",
                    T::marks().name,
                    other.short_display()
                ),
                loc,
            )),
        }
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        T::json_schema(ctx)
    }
}

impl<Tr: ?Sized + Send + Sync + 'static> ConfluidValue for SharedTrait<Tr> {
    fn type_label() -> &'static str {
        std::any::type_name::<Tr>()
    }

    fn to_confluid_value(&self) -> Value {
        Value::Object(self.object.clone())
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        _constraints: &FieldConstraints,
        _mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        let full_field = format!("{target}.{field}");
        let obj = value_to_object_cell(val, std::any::type_name::<Tr>(), &full_field, loc)?;
        SharedTrait::from_object(obj, loc)
    }

    fn json_schema(_ctx: &mut SchemaContext) -> JsonValue {
        json!({
            "type": "object",
            "title": std::any::type_name::<Tr>(),
            "additionalProperties": true
        })
    }
}

impl<T: ConfluidValue> ConfluidValue for Partial<T> {
    fn type_label() -> &'static str {
        "Partial"
    }

    fn to_confluid_value(&self) -> Value {
        match &self.source {
            PartialSource::Marker(m) => Value::Target(m.clone()),
            PartialSource::Preset(v) => v.clone(),
        }
    }

    fn from_confluid_field(
        val: Value,
        target: &str,
        field: &str,
        _constraints: &FieldConstraints,
        _mode: ValidationMode,
        loc: Option<&YamlLoc>,
    ) -> Result<Self, ConfluidError> {
        match val {
            Value::Target(marker) => Ok(Partial::from_marker(marker)),
            Value::Object(obj) => {
                // Convert an already-built object back to a Partial marker if handed in.
                let marker = crate::dumper::object_to_marker(&obj, true);
                Ok(Partial::from_marker(marker))
            }
            other => Err(ConfluidError::construction(
                format!(
                    "{target}.{field}: expected Partial<{}> marker, got {}",
                    T::type_label(),
                    other.short_display()
                ),
                loc,
            )),
        }
    }

    fn json_schema(ctx: &mut SchemaContext) -> JsonValue {
        T::json_schema(ctx)
    }
}
