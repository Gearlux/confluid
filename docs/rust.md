# Rust Guide

Confluid ships a native Rust implementation (`rust/confluid` and `rust/confluid-macros`)
with full YAML, interpolation, scope, broadcasting, `dump()`, `hydraide`, and JSON Schema
parity with the Python package. Mixed Python and Rust workflows read and emit the exact
same YAML documents (both the authoring tag form and the plain reserved-key form),
honour the same `CONFLUID_VALIDATE_*` environment variables, and resolve `pkg://`
includes across shared environments.

For the nine-pass pipeline see [The Lifecycle](lifecycle.md); for markers and deferred
construction see [Targets & Deferred Initialization](targets.md); for scoping and
precedence see [Broadcasting & Ordered Matching](broadcasting.md); for conditional
overlays see [Scopes](scopes.md); for the preprocessor see [hydraide](hydraide.md); for
design rationale see [Architecture Decisions](architecture.md).

## Install

The crates are not on crates.io. `confluid` takes `loggair` by path from the checkout beside it, so it builds where
`confluid` and `loggair` are checked out side by side; a crate there depends on it by path:

```toml
# Cargo.toml
[dependencies]
confluid = { path = "../confluid/rust/confluid" }
# Optional features:
# confluid = { path = "../confluid/rust/confluid", features = ["env", "cli"] }
```

| Feature | Default | Enables |
|---|---|---|
| `schema` | yes | `schema_of`, `registry_schema`, `sanitize_schema`, and the 3-point validation policy |
| `env` | no | `load_workspace_env` upward `.env` loader (`dotenvy`) |
| `cli` | no | The standalone `hydraide` binary (`emit`, `check`, `completion`) |

Rust 1.80 or newer (2021 edition).

## Declaring configurable types and factories

`#[configurable]` registers structs, `#[output]` getters on `impl` blocks, and builder
functions into the global `inventory` registry at link time — no runtime import step is
needed for compiled Rust types (`import:` entries in shared YAML are silently tolerated).

```rust
use indexmap::IndexMap;
use confluid::{configurable, Partial, Shared, SharedTrait, Value};

pub trait Optimizer: Send + Sync {
    fn step_lr(&self) -> f64;
}

#[configurable(category = "optim", task = "classification", role = "optimizer")]
#[derive(Debug)]
pub struct AdamW {
    #[default = 0.001]
    #[constraints(gt = 0.0, le = 10.0)]
    pub lr: f64,
    #[default = 0.01]
    pub weight_decay: f64,
}

impl Optimizer for AdamW {
    fn step_lr(&self) -> f64 {
        self.lr
    }
}

#[configurable]
impl AdamW {
    pub fn register_traits(reg: &mut confluid::TraitRegistrar<Self>) {
        reg.implement::<dyn Optimizer>(|arc| arc);
    }

    #[output]
    pub fn effective_lr(&self) -> f64 {
        self.lr * (1.0 - self.weight_decay)
    }
}

#[configurable(strict_attrs = true, solidify = Self::on_solidify)]
#[derive(Debug)]
pub struct Trainer {
    #[mandatory]
    pub epochs: usize,
    #[no_broadcast]
    #[default = "default_run".to_string()]
    pub name: String,
    pub optimizer: SharedTrait<dyn Optimizer>,
    pub scheduler_factory: Partial<AdamW>,
    #[extra_kwargs]
    pub extra: IndexMap<String, Value>,
}

impl Trainer {
    fn on_solidify(&mut self) -> Result<(), confluid::ConfluidError> {
        Ok(())
    }
}
```

Supported container and field annotations:

- **`#[configurable(name = "...")]`** — the name a marker uses for the type (default: the struct's or
  function's name). A dotted name (`name = "pkg.mod.Widget"`, a twin named by its Python class's path)
  also takes a class block under its last part (`Widget: {lr: 0.5}`), as Python's `__name__` does.
- **`#[default = expr]`** — declares an optional slot's default value (fields of type `Option<T>` default to `None` automatically).
- **`#[mandatory]`** — marks a required input slot surfaced by `input_specs()`. A mandatory slot with a default is built with that default when it is left out, as Python's `Mandatory[T] = d` is; one without a default is refused.
- **`#[no_broadcast]`** — opts the field out of bare and `**` broadcast sweeps (only exact addressed writes apply); `#[configurable(broadcast = false)]` opts out the whole struct.
- **`#[constraints(gt = ..., ge = ..., lt = ..., le = ..., min_len = ..., max_len = ..., pattern = "...")]`** — attaches numeric/length/regex bounds enforced by the validation policy (`strict` / `warn` / `off`) and exported by `schema_of`.
- **`#[extra_kwargs]`** — routes unknown *addressed* keys into an `IndexMap<String, Value>` constructor parameter while keeping bare broadcast keys out of `extra`.
- **`Shared<T>` (`Arc<RwLock<T>>`) and `SharedTrait<dyn Tr>`** — preserve reference identity across `!ref:` / `_ref_` pointers and in-place `configure()` calls.
- **`Partial<T>`** — holds a deferred `!partial:` (`_partial_: true`) marker until `.flow(extra_kwargs)` materializes it, caching repeat zero-arg flows unless the target is marked `random = true`.

Plain builder functions can also be registered directly:

```rust
#[configurable(name = "seeded_noise", random = true)]
pub fn make_seeded_noise(#[default = 1.0] scale: f64) -> f64 {
    scale
}
```

## Loading, stages, and held texts

`load()` runs all nine passes and returns a `Value` tree whose root keys can be extracted
with `.get_typed::<T>(key)`:

```rust
use confluid::{load, load_with, LoadOptions, Shared, Stage};

let doc = load_with(
    "experiment.yaml",
    &LoadOptions::default()
        .scopes(["framework=torch", "debug"])
        .until(Stage::Objects),
)?;
let trainer: Shared<Trainer> = doc.get_typed("trainer")?;
```

- **Stopping early:** `Stage::Raw` stops after YAML parse; `Stage::Document` resolves `include:` + scopes + dotted keys + `${...}` interpolation; `Stage::Settled` runs Pass 7 broadcasting without constructing Rust structs; `Stage::Objects` constructs and runs `solidify` hooks.
- **Unsaved buffers (`texts`):** `LoadOptions::default().texts([("variant.yaml", "include: base.yaml\nlr: 0.02\n")])` resolves both the root path and nested `include:` entries from memory before touching disk.
- **Search paths and `pkg://`:** relative paths probe CWD -> `./config/` -> XDG (`set_app_name`). `pkg://<distribution>/<path>` resolves installed distributions from `CONFLUID_PKG_PATH`, active `.venv` `*.dist-info` metadata (`direct_url.json` / `RECORD`), and workspace `workspace.toml` roots.

## Configuring live objects and inspecting reports

`configure` and `configure_from_file` mutate existing `Shared<T>` graphs in place using
the same document-order precedence rule, never invoking `#[output]` getters during
discovery, dump, or apply:

```rust
use confluid::{configure, new_shared};

let opt = new_shared(AdamW { lr: 0.001, weight_decay: 0.01 });
let report = configure(&opt, "AdamW:\n  lr: 0.0005\n")?;
assert_eq!(opt.read().unwrap().lr, 0.0005);
println!("{}", report.summary());
```

Wrap `load`, `flow`, or `configure` inside `collect_report(|| ...)` to capture every
applied, failed, and unused key — including `report.explain(key)` contest ledgers.

## Dumping, schemas, and `hydraide`

- **Serialization:** `dump(&value)` emits reloadable plain YAML with automatic `&anchor` / `*alias` deduplication for shared instances and `$$` escaping for literal `$` strings; `dump_with(&value, &DumpOptions::default().defaults(true).qualified(true))` controls defaults and qualified paths; `dump_key(&value, false)` computes a fast structural comparison key without formatting YAML; `register_dump_spelling` registers custom scalar/map representations for domain types.
- **Schemas and notes:** `schema_of("Trainer")` exports a JSON Schema Draft 2020-12 document; `sanitize_schema(&schema)` downgrades schemas for strict tool-calling APIs while emitting repeated `$defs` in full once; `document_notes(path)` extracts key comments, section headers, scopes, and target feeds directly from YAML source text.
- **Preprocessor (`hydraide`):** `confluid::hydraide::emit` and `check` resolve any tag-form or plain-form config into canonical plain YAML. With `--features cli`:

```bash
cargo run --features cli --bin hydraide -- emit experiment.yaml --scope debug -o resolved.yaml
cargo run --features cli --bin hydraide -- check resolved.yaml
eval "$(cargo run --features cli --bin hydraide -- completion zsh)"
```

Runnable Rust examples live in `rust/confluid/examples/lifecycle_demo.rs` and
`rust/confluid/examples/polymorphic_di.rs`.

## Where it differs from Python

| | Python | Rust |
|---|---|---|
| errors | one exception class each | variants of `ConfluidError`; `IntrospectionError`, `PythonDumpError` and `SourceChangedError` have none: the crate reads no Python source and writes no Python |
| how a class registers | `@configurable`, found through entry points (`load_configurables`) | `#[configurable]`, collected at link time; `ConfluidRegistry::from_inventory` |
| the registry | `get_registry()`, `get_class`, `key_for`, `register_class` | `global_registry()`, `resolve_class` / `get_entry`, `key_for_type_id`, `register_entry` |
| listing what is registered | `list_categories`, `list_groups`, `list_roles`, `list_tasks`, `list_frameworks` | `list_classes` with a `RegistryFilter`; the axes' values are not listed |
| a class's marks | also `display_name`, `no_capture`, `strict_typing`, `broadcast_declared` | not there |
| checking a value | pydantic (`validate_kwargs`, `validate_model`, `validate_setattr`) | the slot's Rust type and its `FieldConstraints`; `override_init_mode` is `with_init_mode` |
| a parameter's text | parsed from the docstring (`parse_param_docs`), or from the source (`source_params`) | the slot's doc comment, read by the derive macro |
| keys nothing used | `ConfigurationReport.log_unused()` logs them | `unused()` answers them, the caller logs |
| a variadic parameter | `refuse_if_variadic_name` | a Rust type has none |
| the active context, a reference path | `get_active_context`, `resolve_reference_path` | `current_context`, `lookup_path` |

## Following the Python package

`rust/parity.toml` lists which Rust file follows which Python module or name, and which Python modules have no Rust
file. `aisland parity` reads it and says what changed on either side since the pairs were last accepted: a Python
signature, default or public name, a changed body with its commits, or the Rust file. After bringing a pair together
again, record it with `aisland parity --accept --pair <rust file>` and commit `rust/parity.lock.json` with the
change. A new Rust file gets its pair in the ledger in the same change.
