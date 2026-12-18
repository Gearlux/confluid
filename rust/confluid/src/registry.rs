//! Global & isolated `ConfluidRegistry`: link-time `inventory` collection, runtime `register`,
//! 5-axis reverse indices (`category`, `group`, `task`, `role`, `framework`), `@axis=value` and
//! `@axis=$key` target selectors, and `shortest_unique_paths`.

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock, RwLock};

use indexmap::IndexMap;

use crate::error::{ConfluidError, YamlLoc};
use crate::fluid::Value;
use crate::traits::{
    make_shared_object, BroadcastPolicy, Configurable, InputSpec, Marks, OutputSpec, SchemaContext,
    SlotSpec,
};
use crate::validation::ValidationMode;

/// The five discovery axes a lookup or `@axis=value` selector may filter on.
pub const SELECTOR_AXES: &[&str; 5] = &["category", "group", "task", "role", "framework"];

/// Builder function signature stored in the registry for structs and `#[configurable] fn` targets.
pub type TargetBuilderFn = dyn Fn(
        &mut IndexMap<String, Value>,
        &IndexMap<String, Value>,
        &IndexMap<String, Value>,
        ValidationMode,
        Option<&YamlLoc>,
    ) -> Result<Value, ConfluidError>
    + Send
    + Sync
    + 'static;

/// Schema builder function signature stored on a `RegistryEntry`.
pub type TargetSchemaFn = dyn Fn(&mut SchemaContext) -> serde_json::Value + Send + Sync + 'static;

/// Static function pointer for struct builders.
pub type StructBuildFnPtr = fn(
    &mut IndexMap<String, Value>,
    &IndexMap<String, Value>,
    &IndexMap<String, Value>,
    ValidationMode,
    Option<&YamlLoc>,
) -> Result<Value, ConfluidError>;

/// Static function pointer for `#[configurable] fn` builders.
pub type FunctionBuildFnPtr = fn(
    &mut IndexMap<String, Value>,
    ValidationMode,
    Option<&YamlLoc>,
) -> Result<Value, ConfluidError>;

/// Compile-time `inventory` submission builder variant.
#[derive(Clone, Copy)]
pub enum SubmissionBuilder {
    /// Struct builder receiving `(kwargs, captured, extra, mode, loc)`.
    Struct(StructBuildFnPtr),
    /// Function builder receiving `(kwargs, mode, loc)`.
    Function(FunctionBuildFnPtr),
}

/// Compile-time `inventory` submission emitted by `#[configurable]` on structs and functions.
pub struct RegistrySubmission {
    /// Concrete `TypeId` identifying this target.
    pub type_id: fn() -> TypeId,
    /// Static `Marks` constructor.
    pub marks: fn() -> Marks,
    /// Declared `SlotSpec` list constructor.
    pub slots: fn() -> Vec<SlotSpec>,
    /// Materialization thunk returning `Value::Object` (for structs) or `Value` (for functions).
    pub build: SubmissionBuilder,
    /// JSON Schema generator for this target.
    pub schema: fn(&mut SchemaContext) -> serde_json::Value,
    /// Whether this target is a struct (`true`) or a function (`false`).
    pub is_struct: bool,
}

impl RegistrySubmission {
    /// Submission helper invoked by `#[configurable]` on structs.
    pub const fn for_struct<T: Configurable>() -> Self {
        fn type_id_of<T: 'static>() -> TypeId {
            TypeId::of::<T>()
        }
        fn build_struct<T: Configurable>(
            kwargs: &mut IndexMap<String, Value>,
            captured: &IndexMap<String, Value>,
            extra: &IndexMap<String, Value>,
            mode: ValidationMode,
            loc: Option<&YamlLoc>,
        ) -> Result<Value, ConfluidError> {
            let inst = T::from_confluid_kwargs(kwargs, mode, loc)?;
            let arc = Arc::new(RwLock::new(inst));
            let obj = make_shared_object(arc, captured.clone(), extra.clone());
            Ok(Value::Object(obj))
        }
        fn schema_struct<T: Configurable>(ctx: &mut SchemaContext) -> serde_json::Value {
            crate::schema::build_struct_object_schema::<T>(ctx)
        }
        Self {
            type_id: type_id_of::<T>,
            marks: T::marks,
            slots: T::slots,
            build: SubmissionBuilder::Struct(build_struct::<T>),
            schema: schema_struct::<T>,
            is_struct: true,
        }
    }

    /// Submission helper invoked by `#[configurable]` on builder `fn` items.
    pub const fn for_function(
        tid_fn: fn() -> TypeId,
        marks_fn: fn() -> Marks,
        slots_fn: fn() -> Vec<SlotSpec>,
        call_fn: FunctionBuildFnPtr,
    ) -> Self {
        fn empty_fn_schema(_ctx: &mut SchemaContext) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        Self {
            type_id: tid_fn,
            marks: marks_fn,
            slots: slots_fn,
            build: SubmissionBuilder::Function(call_fn),
            schema: empty_fn_schema,
            is_struct: false,
        }
    }
}

/// Compile-time `inventory` submission emitted by `#[output]` methods inside `#[configurable] impl`.
pub struct OutputSubmission {
    /// `TypeId` of the owning `#[configurable]` struct.
    pub owner_type_id: fn() -> TypeId,
    /// `OutputSpec` constructor.
    pub spec: fn() -> OutputSpec,
}

inventory::collect!(RegistrySubmission);
inventory::collect!(OutputSubmission);

/// Owned registration metadata (supports both static `#[configurable]` and runtime `register(...)`).
#[derive(Debug, Clone)]
pub struct EntryMarks {
    /// Registered short name.
    pub name: String,
    /// Normalized module path (`"."`-separated).
    pub module: String,
    /// Source file path.
    pub file: String,
    /// Source 1-based line.
    pub line: u32,
    /// Category (`"task_role"` or explicit).
    pub category: Option<String>,
    /// Presentation group (`"fft/torch"`).
    pub group: Option<String>,
    /// Task axis.
    pub task: Option<String>,
    /// Role axis.
    pub role: Option<String>,
    /// Framework axis.
    pub framework: Option<String>,
    /// Broadcast policy.
    pub broadcast: BroadcastPolicy,
    /// Strict attribute mode.
    pub strict_attrs: bool,
    /// Random target mark (`Partial` re-executes on every `flow()`).
    pub random: bool,
    /// Constant target mark.
    pub constant: bool,
    /// Eager constructor mark.
    pub eager: bool,
    /// Validation enabled flag.
    pub validate: bool,
    /// Accepts arbitrary `**kwargs`.
    pub accepts_var_kwargs: bool,
    /// Additional broadcastable attribute names.
    pub broadcast_attrs: Vec<String>,
    /// Docstring summary.
    pub description: Option<String>,
}

impl From<Marks> for EntryMarks {
    fn from(m: Marks) -> Self {
        let derived_cat = match (m.category, m.task, m.role) {
            (Some(c), _, _) => Some(c.to_string()),
            (None, Some(t), Some(r)) => Some(format!("{t}_{r}")),
            _ => None,
        };
        Self {
            name: m.name.to_string(),
            module: if m.module.is_empty() {
                "confluid".to_string()
            } else {
                m.module.replace("::", ".")
            },
            file: m.file.to_string(),
            line: m.line,
            category: derived_cat,
            group: m.group.map(str::to_string),
            task: m.task.map(str::to_string),
            role: m.role.map(str::to_string),
            framework: m.framework.map(str::to_string),
            broadcast: m.broadcast,
            strict_attrs: m.strict_attrs,
            random: m.random,
            constant: m.constant,
            eager: m.eager,
            validate: m.validate,
            accepts_var_kwargs: m.accepts_var_kwargs,
            broadcast_attrs: m.broadcast_attrs.iter().map(|s| (*s).to_string()).collect(),
            description: m.description.map(str::to_string),
        }
    }
}

impl EntryMarks {
    /// Return the 5 discovery axis values in `SELECTOR_AXES` order.
    pub fn axis_values(&self) -> [Option<&str>; 5] {
        [
            self.category.as_deref(),
            self.group.as_deref(),
            self.task.as_deref(),
            self.role.as_deref(),
            self.framework.as_deref(),
        ]
    }
}

/// One registered configurable target (struct or builder function).
#[derive(Clone)]
pub struct RegistryEntry {
    /// Optional `TypeId` (unique per struct/fn).
    pub type_id: Option<TypeId>,
    /// Canonical dotted key (`module.Name`, always contains `.`, never `<`).
    pub key: String,
    /// Registered short name (`Name`).
    pub name: String,
    /// Metadata marks.
    pub marks: EntryMarks,
    /// Declared input slots.
    pub slots: Vec<SlotSpec>,
    /// Declared `#[output]` specs.
    pub outputs: Vec<OutputSpec>,
    /// Materialization callable.
    pub builder: Arc<TargetBuilderFn>,
    /// JSON Schema callable.
    pub schema_builder: Arc<TargetSchemaFn>,
    /// True if struct, false if function/closure.
    pub is_struct: bool,
}

impl std::fmt::Debug for RegistryEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryEntry")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("marks", &self.marks)
            .finish()
    }
}

impl RegistryEntry {
    /// `"pkg.mod.Name (role=loss, framework=keras)"` description for ambiguity errors.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        for (axis, val) in SELECTOR_AXES.iter().zip(self.marks.axis_values()) {
            if let Some(v) = val {
                parts.push(format!("{axis}={v}"));
            }
        }
        if parts.is_empty() {
            self.key.clone()
        } else {
            format!("{} ({})", self.key, parts.join(", "))
        }
    }
}

/// Split `"Name@axis=value,axis=value"` into `(name, selectors)`.
///
/// Raises `ConfluidError::Configuration` on malformed pairs or unknown selector axes.
pub fn parse_target_spec(
    spec: &str,
    loc: Option<&YamlLoc>,
) -> Result<(String, IndexMap<String, String>), ConfluidError> {
    let Some((name, tail)) = spec.split_once('@') else {
        return Ok((spec.to_string(), IndexMap::new()));
    };
    if name.trim().is_empty() {
        return Err(ConfluidError::config(
            format!("malformed class selector in {spec:?}: missing target name before '@'"),
            loc,
        ));
    }
    let mut selectors = IndexMap::new();
    for part in tail.split(',') {
        let Some((raw_axis, raw_val)) = part.split_once('=') else {
            return Err(ConfluidError::config(
                format!(
                    "malformed class selector in {spec:?}: expected 'axis=value' pairs separated by ',', got {part:?}"
                ),
                loc,
            ));
        };
        let axis = raw_axis.trim();
        let val = raw_val.trim();
        if axis.is_empty() || val.is_empty() {
            return Err(ConfluidError::config(
                format!(
                    "malformed class selector in {spec:?}: expected 'axis=value' pairs separated by ',', got {part:?}"
                ),
                loc,
            ));
        }
        if !SELECTOR_AXES.contains(&axis) {
            return Err(ConfluidError::config(
                format!(
                    "unknown selector axis {axis:?} in {spec:?} — must be one of {}",
                    SELECTOR_AXES.join(", ")
                ),
                loc,
            ));
        }
        selectors.insert(axis.to_string(), val.to_string());
    }
    Ok((name.to_string(), selectors))
}

/// Resolve `$key` selector values against `context` (the active configuration document).
pub fn resolve_selector_values(
    selectors: &IndexMap<String, String>,
    context: Option<&Value>,
    loc: Option<&YamlLoc>,
) -> Result<IndexMap<String, String>, ConfluidError> {
    if selectors.is_empty() {
        return Ok(IndexMap::new());
    }
    let mut out = IndexMap::with_capacity(selectors.len());
    for (axis, raw_val) in selectors {
        if let Some(path) = raw_val.strip_prefix('$') {
            let found =
                context.and_then(|ctx| crate::resolver::lookup_path(path, ctx).ok().flatten());
            let Some(val) = found else {
                return Err(ConfluidError::config(
                    format!(
                        "selector {axis}=${path} could not be resolved — no key {path:?} in the active configuration. Define it (e.g. `{path}: torch` at the top level, or inside the matching scope block) or write the value literally."
                    ),
                    loc,
                ));
            };
            let rendered = match val {
                Value::Str(s) => s,
                Value::Int(i) => i.to_string(),
                Value::Bool(b) => b.to_string(),
                other => {
                    return Err(ConfluidError::config(
                        format!(
                            "selector {axis}=${path} resolved to non-scalar {}",
                            other.short_display()
                        ),
                        loc,
                    ));
                }
            };
            out.insert(axis.clone(), rendered);
        } else {
            out.insert(axis.clone(), raw_val.clone());
        }
    }
    Ok(out)
}

#[derive(Clone, Default)]
struct RegistryInner {
    entries: IndexMap<String, Vec<RegistryEntry>>,
    by_key: IndexMap<String, RegistryEntry>,
    by_type_id: HashMap<TypeId, String>,
    by_category: BTreeMap<String, BTreeSet<String>>,
    by_group: BTreeMap<String, BTreeSet<String>>,
    by_task: BTreeMap<String, BTreeSet<String>>,
    by_role: BTreeMap<String, BTreeSet<String>>,
    by_framework: BTreeMap<String, BTreeSet<String>>,
}

impl RegistryInner {
    fn index_entry(&mut self, entry: &RegistryEntry) {
        if let Some(ref v) = entry.marks.category {
            self.by_category
                .entry(v.clone())
                .or_default()
                .insert(entry.key.clone());
        }
        if let Some(ref v) = entry.marks.group {
            self.by_group
                .entry(v.clone())
                .or_default()
                .insert(entry.key.clone());
        }
        if let Some(ref v) = entry.marks.task {
            self.by_task
                .entry(v.clone())
                .or_default()
                .insert(entry.key.clone());
        }
        if let Some(ref v) = entry.marks.role {
            self.by_role
                .entry(v.clone())
                .or_default()
                .insert(entry.key.clone());
        }
        if let Some(ref v) = entry.marks.framework {
            self.by_framework
                .entry(v.clone())
                .or_default()
                .insert(entry.key.clone());
        }
    }

    fn unindex_entry(&mut self, entry: &RegistryEntry) {
        for (opt, idx) in [
            (&entry.marks.category, &mut self.by_category),
            (&entry.marks.group, &mut self.by_group),
            (&entry.marks.task, &mut self.by_task),
            (&entry.marks.role, &mut self.by_role),
            (&entry.marks.framework, &mut self.by_framework),
        ] {
            if let Some(v) = opt {
                if let Some(set) = idx.get_mut(v) {
                    set.remove(&entry.key);
                    if set.is_empty() {
                        idx.remove(v);
                    }
                }
            }
        }
    }

    fn claim_key(&self, base_key: &str, type_id: Option<TypeId>) -> String {
        let sanitized = base_key.replace("::", ".").replace(['<', '>'], "");
        let dotted = if sanitized.contains('.') {
            sanitized
        } else {
            format!("runtime.{sanitized}")
        };
        if let Some(existing) = self.by_key.get(&dotted) {
            if type_id.is_some() && existing.type_id == type_id {
                return dotted;
            }
            let mut n = 2usize;
            loop {
                let candidate = format!("{dotted}~{n}");
                if !self.by_key.contains_key(&candidate) {
                    return candidate;
                }
                n += 1;
            }
        }
        dotted
    }

    fn insert_entry(&mut self, mut entry: RegistryEntry) {
        if entry.marks.random && entry.marks.constant {
            return;
        }
        // Re-registration of the same TypeId replaces the old entry cleanly.
        if let Some(tid) = entry.type_id {
            if let Some(old_key) = self.by_type_id.remove(&tid) {
                if let Some(old_entry) = self.by_key.shift_remove(&old_key) {
                    self.unindex_entry(&old_entry);
                    if let Some(vec) = self.entries.get_mut(&old_entry.name) {
                        vec.retain(|e| e.key != old_key);
                        if vec.is_empty() {
                            self.entries.shift_remove(&old_entry.name);
                        }
                    }
                }
            }
        }
        let key = self.claim_key(&entry.key, entry.type_id);
        entry.key = key.clone();
        if let Some(tid) = entry.type_id {
            self.by_type_id.insert(tid, key.clone());
        }
        self.index_entry(&entry);
        self.by_key.insert(key, entry.clone());
        self.entries
            .entry(entry.name.clone())
            .or_default()
            .push(entry);
    }

    fn public_key(&self, entry: &RegistryEntry) -> String {
        match self.entries.get(&entry.name) {
            Some(list) if list.len() == 1 => entry.name.clone(),
            _ => entry.key.clone(),
        }
    }
}

/// Snapshot of registry state for isolated unit tests.
#[derive(Clone)]
pub struct RegistrySnapshot(RegistryInner);

/// Central thread-safe registry for configurable structs and builder functions.
pub struct ConfluidRegistry {
    inner: RwLock<RegistryInner>,
}

/// Filter options for [`ConfluidRegistry::list_classes`] and [`ConfluidRegistry::get_entry_filtered`].
#[derive(Debug, Clone, Default)]
pub struct RegistryFilter<'a> {
    /// Category filter.
    pub category: Option<&'a str>,
    /// Group filter.
    pub group: Option<&'a str>,
    /// Task filter.
    pub task: Option<&'a str>,
    /// Role filter.
    pub role: Option<&'a str>,
    /// Framework filter.
    pub framework: Option<&'a str>,
}

impl ConfluidRegistry {
    /// Construct an empty registry (not pre-populated from `inventory`).
    pub fn new_empty() -> Self {
        Self {
            inner: RwLock::new(RegistryInner::default()),
        }
    }

    /// Construct a registry populated from all `inventory`-submitted `#[configurable]` items.
    pub fn from_inventory() -> Self {
        let mut inner = RegistryInner::default();
        let mut outputs_by_tid: HashMap<TypeId, Vec<OutputSpec>> = HashMap::new();
        for out_sub in inventory::iter::<OutputSubmission> {
            outputs_by_tid
                .entry((out_sub.owner_type_id)())
                .or_default()
                .push((out_sub.spec)());
        }
        for sub in inventory::iter::<RegistrySubmission> {
            let tid = (sub.type_id)();
            let raw_marks = (sub.marks)();
            let base_key = raw_marks.canonical_key();
            let emarks = EntryMarks::from(raw_marks);
            let slots = (sub.slots)();
            let outputs = outputs_by_tid.get(&tid).cloned().unwrap_or_default();
            let builder_arc: Arc<TargetBuilderFn> = match sub.build {
                SubmissionBuilder::Struct(sfn) => Arc::new(sfn),
                SubmissionBuilder::Function(ffn) => {
                    Arc::new(move |kw, _cap, _ext, mode, loc| ffn(kw, mode, loc))
                }
            };
            let schema_fn = sub.schema;
            let entry = RegistryEntry {
                type_id: Some(tid),
                key: base_key,
                name: emarks.name.clone(),
                marks: emarks,
                slots,
                outputs,
                builder: builder_arc,
                schema_builder: Arc::new(schema_fn),
                is_struct: sub.is_struct,
            };
            inner.insert_entry(entry);
        }
        Self {
            inner: RwLock::new(inner),
        }
    }

    /// Capture a snapshot of the current registry state (for test isolation).
    pub fn snapshot(&self) -> RegistrySnapshot {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        RegistrySnapshot(g.clone())
    }

    /// Restore a previously captured snapshot.
    pub fn restore(&self, snap: RegistrySnapshot) {
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        *g = snap.0;
    }

    /// Register a custom `RegistryEntry` at runtime (validation-free `register()` parity).
    pub fn register_entry(&self, entry: RegistryEntry) -> Result<String, ConfluidError> {
        if entry.name.trim().is_empty() {
            return Err(ConfluidError::ConfigurableDefinition {
                message: "registered target name cannot be empty".to_string(),
            });
        }
        if entry.marks.random && entry.marks.constant {
            return Err(ConfluidError::ConfigurableDefinition {
                message: format!(
                    "target '{}': `random` and `constant` marks are mutually exclusive",
                    entry.name
                ),
            });
        }
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        g.insert_entry(entry.clone());
        Ok(g.by_type_id
            .get(&entry.type_id.unwrap_or_else(TypeId::of::<()>))
            .cloned()
            .unwrap_or(entry.key))
    }

    /// Register a runtime builder closure under `name`.
    pub fn register_callable<F>(
        &self,
        name: impl Into<String>,
        marks: EntryMarks,
        slots: Vec<SlotSpec>,
        callable: F,
    ) -> Result<String, ConfluidError>
    where
        F: Fn(&mut IndexMap<String, Value>, Option<&YamlLoc>) -> Result<Value, ConfluidError>
            + Send
            + Sync
            + 'static,
    {
        let short_name = name.into();
        let key = format!("{}.{}", marks.module, short_name);
        let entry = RegistryEntry {
            type_id: None,
            key,
            name: short_name,
            marks,
            slots,
            outputs: Vec::new(),
            builder: Arc::new(move |kw, _cap, _ext, _mode, loc| callable(kw, loc)),
            schema_builder: Arc::new(|_ctx| serde_json::json!({"type": "object"})),
            is_struct: false,
        };
        self.register_entry(entry)
    }

    /// Canonical dotted key for `tid`, if registered.
    pub fn key_for_type_id(&self, tid: TypeId) -> Option<String> {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.by_type_id.get(&tid).cloned()
    }

    /// Public key (bare when unambiguous, dotted when ambiguous) for `tid`.
    pub fn public_key_for_type_id(&self, tid: TypeId) -> Option<String> {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let key = g.by_type_id.get(&tid)?;
        let entry = g.by_key.get(key)?;
        Some(g.public_key(entry))
    }

    /// List public keys of all registered classes matching `filter` (intersection across axes).
    /// Every returned string is a valid argument to [`Self::get_entry`].
    pub fn list_classes(&self, filter: &RegistryFilter<'_>) -> Vec<String> {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut allowed: Option<BTreeSet<String>> = None;
        for (opt_val, index) in [
            (filter.category, &g.by_category),
            (filter.group, &g.by_group),
            (filter.task, &g.by_task),
            (filter.role, &g.by_role),
            (filter.framework, &g.by_framework),
        ] {
            if let Some(val) = opt_val {
                let bucket = index.get(val).cloned().unwrap_or_default();
                allowed = Some(match allowed {
                    None => bucket,
                    Some(prev) => prev.intersection(&bucket).cloned().collect(),
                });
            }
        }
        let mut out = Vec::new();
        for entry in g.by_key.values() {
            if let Some(ref set) = allowed {
                if !set.contains(&entry.key) {
                    continue;
                }
            }
            out.push(g.public_key(entry));
        }
        out
    }

    /// Look up a single `RegistryEntry` by bare name, dotted key, or `Name@axis=val` spec.
    ///
    /// Returns `Ok(None)` if unknown, `Ok(Some(entry))` if unique, and `Err(AmbiguousClass)` if
    /// multiple entries match.
    pub fn get_entry_filtered(
        &self,
        spec: &str,
        filter: &RegistryFilter<'_>,
        context: Option<&Value>,
        loc: Option<&YamlLoc>,
    ) -> Result<Option<RegistryEntry>, ConfluidError> {
        let (raw_name, raw_selectors) = parse_target_spec(spec, loc)?;
        let selectors = resolve_selector_values(&raw_selectors, context, loc)?;
        let norm_name = raw_name.replace("::", ".");

        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());

        let matches_filters = |e: &RegistryEntry| -> bool {
            let eff_cat = selectors
                .get("category")
                .map(String::as_str)
                .or(filter.category);
            let eff_grp = selectors.get("group").map(String::as_str).or(filter.group);
            let eff_tsk = selectors.get("task").map(String::as_str).or(filter.task);
            let eff_rol = selectors.get("role").map(String::as_str).or(filter.role);
            let eff_fwk = selectors
                .get("framework")
                .map(String::as_str)
                .or(filter.framework);
            if let Some(v) = eff_cat {
                if e.marks.category.as_deref() != Some(v) {
                    return false;
                }
            }
            if let Some(v) = eff_grp {
                if e.marks.group.as_deref() != Some(v) {
                    return false;
                }
            }
            if let Some(v) = eff_tsk {
                if e.marks.task.as_deref() != Some(v) {
                    return false;
                }
            }
            if let Some(v) = eff_rol {
                if e.marks.role.as_deref() != Some(v) {
                    return false;
                }
            }
            if let Some(v) = eff_fwk {
                if e.marks.framework.as_deref() != Some(v) {
                    return false;
                }
            }
            true
        };

        // 1. Exact canonical key lookup (`pkg.mod.Name`).
        if let Some(exact) = g.by_key.get(&norm_name) {
            if matches_filters(exact) {
                return Ok(Some(exact.clone()));
            }
            return Ok(None);
        }

        // 2. Dotted suffix match (`mod.Name` matching `my_crate.mod.Name`) if `norm_name` contains `.`.
        if norm_name.contains('.') {
            let suffix = format!(".{norm_name}");
            let candidates: Vec<RegistryEntry> = g
                .by_key
                .values()
                .filter(|e| e.key.ends_with(&suffix) && matches_filters(e))
                .cloned()
                .collect();
            return match candidates.len() {
                0 => Ok(None),
                1 => Ok(candidates.into_iter().next()),
                _ => {
                    let labels: Vec<String> =
                        candidates.iter().map(RegistryEntry::describe).collect();
                    Err(ConfluidError::ambiguous_class(&raw_name, &labels, loc))
                }
            };
        }

        // 3. Bare short-name lookup.
        let Some(list) = g.entries.get(&norm_name) else {
            return Ok(None);
        };
        let candidates: Vec<RegistryEntry> = list
            .iter()
            .filter(|e| matches_filters(e))
            .cloned()
            .collect();
        match candidates.len() {
            0 => Ok(None),
            1 => Ok(candidates.into_iter().next()),
            _ => {
                let labels: Vec<String> = candidates.iter().map(RegistryEntry::describe).collect();
                Err(ConfluidError::ambiguous_class(&raw_name, &labels, loc))
            }
        }
    }

    /// Convenience wrapper over [`Self::get_entry_filtered`] with default filter.
    pub fn get_entry(
        &self,
        spec: &str,
        context: Option<&Value>,
        loc: Option<&YamlLoc>,
    ) -> Result<Option<RegistryEntry>, ConfluidError> {
        self.get_entry_filtered(spec, &RegistryFilter::default(), context, loc)
    }

    /// Resolve a target specification (`strict == false` returns `Ok(None)` on unknown; `strict == true`
    /// raises `ConfluidError::UnknownClass` with `loc`). Always raises `AmbiguousClass` on ambiguity.
    pub fn resolve_class(
        &self,
        spec: &str,
        strict: bool,
        context: Option<&Value>,
        loc: Option<&YamlLoc>,
    ) -> Result<Option<RegistryEntry>, ConfluidError> {
        match self.get_entry(spec, context, loc)? {
            Some(entry) => Ok(Some(entry)),
            None if strict => Err(ConfluidError::unknown_class(spec, loc)),
            None => Ok(None),
        }
    }

    /// Read `EntryMarks` for a registered target name/key.
    pub fn marks_for(&self, spec: &str) -> Result<Option<EntryMarks>, ConfluidError> {
        Ok(self.get_entry(spec, None, None)?.map(|e| e.marks))
    }

    /// Read declared `InputSpec` list for a registered target.
    pub fn input_specs(&self, spec: &str) -> Result<Vec<InputSpec>, ConfluidError> {
        let Some(entry) = self.resolve_class(spec, true, None, None)? else {
            unreachable!()
        };
        Ok(entry.slots.iter().map(InputSpec::from).collect())
    }

    /// Read declared `OutputSpec` list for a registered target.
    pub fn output_specs(&self, spec: &str) -> Result<Vec<OutputSpec>, ConfluidError> {
        let Some(entry) = self.resolve_class(spec, true, None, None)? else {
            unreachable!()
        };
        Ok(entry.outputs)
    }

    /// Compute shortest unique dotted suffixes across all registered canonical keys.
    ///
    /// Unambiguous names map to their short name (`"Adam"`); ambiguous names take as many
    /// trailing dotted segments as needed to disambiguate (`"torch.FourierOp"` vs `"numpy.FourierOp"`).
    pub fn shortest_unique_paths(&self) -> IndexMap<String, String> {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = g.by_key.keys().cloned().collect();
        let segs: Vec<Vec<&str>> = keys.iter().map(|k| k.split('.').collect()).collect();
        let mut out = IndexMap::with_capacity(keys.len());

        for (i, key) in keys.iter().enumerate() {
            let entry = &g.by_key[key];
            if g.entries.get(&entry.name).map_or(0, Vec::len) == 1 {
                out.insert(key.clone(), entry.name.clone());
                continue;
            }
            let my_segs = &segs[i];
            let mut chosen = key.clone();
            for depth in 1..=my_segs.len() {
                let candidate_slice = &my_segs[my_segs.len() - depth..];
                let collisions = segs
                    .iter()
                    .filter(|other| {
                        other.len() >= depth && &other[other.len() - depth..] == candidate_slice
                    })
                    .count();
                if collisions == 1 {
                    chosen = candidate_slice.join(".");
                    break;
                }
            }
            out.insert(key.clone(), chosen);
        }
        out
    }

    /// Hierarchical view of registered targets and their declared slots/defaults.
    pub fn get_hierarchy(&self) -> IndexMap<String, IndexMap<String, Option<Value>>> {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut out = IndexMap::new();
        for entry in g.by_key.values() {
            let pub_k = g.public_key(entry);
            let mut fields = IndexMap::new();
            for s in &entry.slots {
                fields.insert(s.name.to_string(), s.default_value.map(|f| f()));
            }
            out.insert(pub_k, fields);
        }
        out
    }
}

/// Process-wide global `ConfluidRegistry` initialized lazily from `inventory`.
pub fn global_registry() -> &'static ConfluidRegistry {
    static REGISTRY: OnceLock<ConfluidRegistry> = OnceLock::new();
    REGISTRY.get_or_init(ConfluidRegistry::from_inventory)
}
