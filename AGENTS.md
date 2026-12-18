# Confluid Mandates

Rules only. The reasons and measurements are the records of [`docs/architecture.md`](docs/architecture.md) (cited as
§N); usage is the [README](README.md) and the `docs/*.md` topic pages; open work is [`TASKS.md`](TASKS.md). A rule is
the invariant and its pin (run the pin, don't re-derive the behaviour); where it cites a §N, that record names every
code site and test of the mechanism — read it before changing the mechanism. Workspace rules are not repeated here.

## What it is

The hierarchical YAML configuration and dependency-injection engine, package `confluid`, published on PyPI (public
repository `Gearlux/confluid`; the version is `pyproject.toml`'s). Entry points: `load(x, until=…)`, `flow()`,
`configure()`, `dump()`, the `@configurable` / `register` registry, and the introspection surface front ends read
(`to_pydantic`, `parse_param_docs`, `sanitize_schema`, `input_specs` / `output_specs`, the settability predicates).
Console scripts: `hydraide` (`emit`, `check`, `completion`; `confluid/cli.py`) and `confluid-bake` (`confluid/bake.py`).
Depends on `pyyaml`, `loggair` and `typing-extensions` only; pydantic, python-dotenv and Click are the extras
`pydantic`, `env` and `cli`. A native Rust twin lives in `rust/` (crates `confluid` and `confluid-macros`, Rust >=
1.80; §44).

## Structure

Everything is in `confluid/`. Layering `fluid → state → broadcast → engine → loader`, one direction only (§3).

| Module | Owns |
|---|---|
| `keys`, `exceptions` | the reserved key names, a leaf importing nothing of confluid (§30); every error class, root `ConfluidError` |
| `fluid` | the marker classes (`Fluid`, `Target`, `PartialClass`, `Reference`, `ScopeBlock`), `format_yaml_loc`; imports only `keys` |
| `state` | the one engine `ContextVar` (`_ENGINE_STATE`), `active_context`, `collect_report` |
| `merger` | `deep_merge`, `expand_dotted_mapping`, `document_copy` |
| `resolver` | interpolation (pass 6), the path grammar, the quoted-marker refusal, `fold_reference_kwargs` |
| `scopes` | scope blocks: activation, splice, `default_scopes`, dimension discovery |
| `broadcast` | the ONE precedence rule and its machinery (scanner, views, accept-lists, predicates); builds nothing |
| `engine` | `flow` / `cast`; `materialize` (passes 7–9) and `settle` (pass 7), the prepared-data entries `load()` calls; `_flow_recursive` (settle), `instantiate` (build) |
| `loader`, `packages` | YAML parsing and composition (includes, imports, scopes glue) and `load`, which runs passes 1–6; `pkg://<distribution>/<path>` resolution |
| `registry`, `decorators` | the registry, `register_class`, selectors, `marks`; `@configurable` / `register` |
| `introspect` | signature and AST scanning, stdlib + `exceptions` only: `slots`, `init_callable`, `scan_init_body`, `marked_param_names` |
| `partial`, `mandatory`, `no_broadcast` | the `Partial[T]`, `Mandatory[T]`, `NoBroadcast[T]` annotations |
| `configurator` | `configure` / `configure_from_file` (objects → document → pass 7 → apply) |
| `dumper`, `python_dump` | `dump()`, `dump_key()`, `dumpable_kwargs` (the one object→document reconstruction), `to_markers`; `dump_python()` |
| `validation`, `pydantic_export`, `_models` | the init / YAML / tool validation points and their policy; `to_pydantic`; the module its models live in |
| `schema`, `llm_schema`, `notes` | `get_hierarchy`, `parse_param_docs`, the I/O specs; `sanitize_schema`; a config's comments and a class's help read from text |
| `report` | `ConfigurationReport`; a leaf (stdlib + loggair) |
| `hydraide`, `cli`, `spelling` | the plain-form emitter, its Click command, the plain → tags codemod |
| `locate` | go to definition for a config's text; `--serve` for an editor |
| `bake`, `env` | `confluid-bake`; `load_workspace_env` (the `env` extra) |

`editors/vscode/` is the VS Code client of `locate`. `examples/` holds one runnable twin per topic page, plus the
directory examples `ml_experiments/`, `modular_includes/` and `python_script/`. `rust/Cargo.toml` joins `rust/confluid`
(the nine-pass engine, `bin/hydraide.rs`, `examples/`, and integration suites in `tests/`) and `rust/confluid-macros`
(`#[configurable]`).

Docs pages: `lifecycle.md` is the map (the nine passes a document goes through; most rules belong to one pass). By
topic: `targets`, `class-design`, `eager-classes`, `broadcasting`, `scopes`, `interpolation`, `search-paths`,
`configure`, `serialization`, `plain-format`, `hydraide`, `discovery`, `extending-discovery`, `introspection`,
`schema-export`, `io-contract`, `validation`, `strict-attrs`, `errors`, `report`, `concurrency`, `performance`,
`editor`, `rust`, `api-index`.

## Architecture decisions

Each is a record of `docs/architecture.md`, by number.

- Precedence: §3 one precedence rule, in one module · §6 position is settled once · §8 one scanner · §13 the opt-out
  is structural · §22 the cascade knob's three settings.
- Loading: §20 `load()` is the one door · §21 expansion runs before interpolation · §7 interpolation burns in · §31 a
  placeholder's fallback is author text · §25 held texts · §33 `pkg://` configs · §27 malformed key shapes are refused
  at parse time · §46 `${here}` is the folder of the file it is written in.
- Scopes and includes: §1 an activation that matches nothing is an error · §17 includes and scopes settle by
  alternating.
- Markers and construction: §2 `flow()` finishes the object · §5 deferral withholds construction, not configuration ·
  §15 a mapping at a slot means one thing · §18 clone is removed · §24 a deferred marker remembers its last build ·
  §16 an id()-keyed store pins what it keys on.
- Spellings: §11 two spellings, one IR · §19 hydraide · §30 the reserved key names live in a leaf module.
- Introspection and schemas: §12 one slot enumeration · §26 an annotation is a type or `Any` · §28 an accepted string
  reaches the object as its value · §29 a class met again is a forward reference · §34 the instance walk writes the
  path grammar · §35 notes are read from text · §39 an advertised schema writes a definition once · §40 the schema
  mirror builds for every legal signature · §42 a source file rewritten after its import is refused by name.
- Dumping: §41 a dump writes every value · §23 a registrable document spelling · §32 the graph as a Python script ·
  §36 `dump(defaults=True)` · §38 the dump key.
- Registry and surface: §4 a name may map to several classes · §10 unexercised surface is kept until 1.0 · §37 go to
  definition · §43 go to definition finds a class by name in its file as it reads now · §44 native Rust implementation
  under `rust/` shares on-disk and wire contracts.

## Rules

### Lazy Initialization & Zero-Arg Construction; validation

- **The workspace rule "Lazy Initialization & Zero-Arg Construction" is confluid's own:** configuration applies to
  already-built objects, a constructor only stores values, derived state is a read-only `@property`, and a slot is a
  constructor parameter OR an `__init__`-body attribute (a body slot needing runtime injection holds a FRESH
  `PartialClass(...)` per instance, annotated `Partial[T]`). `configure()` never runs a property getter — not in
  dump, discovery or apply (`tests/test_lazy_convention.py`,
  `tests/test_configurator.py::test_configure_never_executes_property_getters`, `docs/class-design.md`).
- **Eager classes are first-class:** a class with required parameters or real work in `__init__` loads, flows and
  dumps through its captured `__confluid_kwargs__` (a missing parameter is a located `ConstructionError`); it SHOULD
  declare `@configurable(eager=True)` (`tests/test_eager.py`, `docs/eager-classes.md`).
- **Every `@configurable` `__init__` is validated against `to_pydantic(cls)`** at three points (init / YAML / tool),
  each strict / warn / off through `set_policy()` or `CONFLUID_VALIDATE_INIT` / `_YAML` / `_TOOL`. A constraint goes
  on the annotation (`Annotated[T, Field(...)]`), never a hand-rolled `if x < 1: raise`; `validate=False` only for an
  intentionally untyped constructor (`tests/test_validation.py`, `docs/validation.md`).
- **Pydantic is optional:** without the `pydantic` extra the three points are off (one log line) and `to_pydantic` /
  `confluid_class_of` raise `ImportError` naming the extra (`tests/test_optional_pydantic.py`).
- **A class whose mirror cannot be built still constructs and warns once** (`validation._model_or_none`, the one
  place the hooks call `to_pydantic`); a typo'd mode is a `ValidationModeError`; warn mode names the marker's location.
- **A string accepted for a number or a bool is passed as that value, at any depth of a plain list, tuple or dict;**
  no other pydantic coercion is adopted (§28, `tests/test_accepted_strings.py`).
- **The YAML-mode switch is context-local** (`override_init_mode`, the `_init_override` ContextVar `get_policy()`
  overlays); never a global swap (the X2 group in `tests/test_concurrency.py`).

### Engine structure and state

- `broadcast` builds nothing (no `flow`, no `_flow_recursive`); the engine imports nothing from `loader`; the reserved
  key names come from `confluid.keys` at the top of the file, never a function-local import (§30,
  `tests/test_load_stages.py`, `tests/test_layering.py`). `flow()` is a dispatcher over `_flow_*` helpers: new marker
  behaviour goes in a helper.
- Names that had users stay re-exported from `engine` (`# noqa: F401`); new code imports from the real home. A test
  capturing broadcast diagnostics patches `confluid.broadcast.logger`.
- **Engine state is ONE `ContextVar`:** inherited by asyncio tasks and `asyncio.to_thread`, not by a raw `Thread` or
  `run_in_executor` (use `copy_context().run` or `active_context`). `active_context(ctx)` is the only activation, and
  it does not enable broadcasting — pass the document: `load(fluid, context=document)` (`docs/concurrency.md`).
- **Every id()-keyed store pins the object it keys on** (§16, `tests/test_memo_pinning.py`). **Per-pass caches key on
  the target OBJECT** (`broadcast._cache_key`), register with `broadcast.register_pass_cache` and are cleared at the
  one site `broadcast.clear_pass_caches()` (§4, `tests/test_duplicate_names.py`).

### `load()`

- **Every stop point is `load(x, until=<Stage>)`,** for a path, YAML text or parsed data alike; never a second entry
  name or a stage for one input shape only (§20, `tests/test_load_stages.py`).
- Parsed-data input is COPIED on entry. Passes 5–6 run ONCE, in `loader._load`; `engine.materialize` and
  `engine.settle` run neither, so runtime kwargs handed to `flow()` keep their text (§20).
- A `Path`, or a one-line `str` ending `.yaml` / `.yml`, NAMES A FILE (a missing one is a `ConfigFileNotFoundError`);
  any other `str` is probed on the search tiers, else parsed as text (`loader._names_a_file`).
- **A new site that reads a config file reads through `loader._held_text`** and asks `loader._exists`, never a bare
  `.exists()`; a held text (`texts=`) is never staged on disk (§25, `tests/test_held_texts.py`).
- `load(x, until="settled")` constructs nothing, and no `Reference` can make it (`tests/test_resolve.py`).

### Slots, signatures and annotations

- **One slot enumeration, `introspect.slots(target)`.** A reader states its rule as a KIND SET
  (`slot_names(target, {...})`), never a re-derived filter; only a kind excludes a slot, never a name. A body-slot
  reader chooses the `Slot.owner` filter explicitly, never a second walk (§12,
  `tests/test_introspection_agreement.py`, `tests/test_introspect.py`).
- **`introspect.init_callable(target)` answers whose signature governs the call;** never read `target.__init__` (a
  function's is `object.__init__`, which accepts everything) (`tests/test_callable_target.py`).
- **A source file rewritten after its import is refused, never read:** `introspect._source_text` is the one
  `getsource` of a constructor; a file that no longer defines the code object's name, in classes of its names (or
  outside every class: a patched-on function), on `co_firstlineno` raises `SourceChangedError` with `file:line`. Never
  judge by the read text alone, and never turn it into "no body slots" (§42,
  `tests/test_introspect.py::test_a_source_rewritten_since_its_import_is_refused_by_name`,
  `::test_an_unchanged_file_is_never_called_changed`).
- **An annotation is a type or `Any`, never text:** `introspect.resolve_string_annotation` is the one resolver for
  quoted annotations and PEP 563 (§26).
- **Annotation markers:** `Partial[T]` and `Mandatory[T]` are `Annotated[Union[T, Fluid], marker]`, `NoBroadcast[T]`
  has no `Fluid` arm; detection is the recursive `introspect.annotation_has_marker`, the names come from
  `marked_param_names`, and `to_pydantic` strips all three.
- **`NoBroadcast` is enforced at the cascade gates** (`broadcast._broadcast_blocked_keys`), never by removing the
  parameter from `_get_acceptable_keys` (`tests/test_no_broadcast.py`).
- **`@output` goes UNDER `@property`** (it stamps `fget`); an output is never a `to_pydantic` field. `Mandatory[T]`
  marks a slot required even when defaulted (`tests/test_io_contract.py`, `docs/io-contract.md`).

### Parsing: two spellings, one IR

- **Tags (`!class:`, `!partial:` / `!lazy:`, `!ref:`, `!scope:`, `!notscope:`) are the authoring form, reserved keys
  (`_target_`, `_partial_`, `_ref_`, `_scope_`, `_notscope_`) the machine form `hydraide` emits.** Both are input and
  produce the same markers; a behaviour reachable from one spelling only is a bug (§11, `tests/test_plain_format.py`).
- The Fluid family is the only in-memory marker form (no dict marker). Tag constructors are registered on
  `loader.ConfluidLoader`, never on the global `yaml.SafeLoader`
  (`tests/test_loader.py::test_global_safe_loader_stays_clean`).
- **The reserved-key path is a parse-time conversion at one site, `loader._reserved_to_marker`:** no reserved-key
  branch in `scopes`, `broadcast`, `engine`, `configurator` or `dumper` (§11).
- **A malformed marker or key shape is a located `ConfigurationError`, never degraded data;** every key-shape refusal
  lives in `loader._refuse_malformed_keys`, and a new mapping-building constructor goes through `_str_keyed_mapping`
  (§27, `tests/test_plain_format.py`, `tests/test_loader.py`).
- **A string is never parsed as a marker:** a value starting with a marker prefix is refused naming the unquoted tag
  and the reserved-key form (§11, `tests/test_resolver.py`).
- **The one codemod is `confluid.spelling.to_tags` (plain → tags);** `convert_file` writes only when `hydraide.emit`
  is unchanged, and generated documents are never converted (§11, `tests/test_spelling.py`).

### hydraide (`docs/hydraide.md`)

- **`hydraide` is the one emitter of the plain form and a WRAPPER over passes 1–7**
  (`dump(load(source, until="settled"))` plus named anchors and the re-emitted `import:`): it adds no pass and refuses
  exactly what `load()` refuses. `load(emit(x)) == load(x)`, `emit(emit(x)) == emit(x)`, byte-identical for both
  spellings (`tests/test_hydraide.py`).
- **Click is imported by `confluid.cli` only.** Exit contract: a located `ConfluidError` is one stderr line and
  exit 1; a usage error exit 2; a stale `check` exit 1 with the diff on stdout; any other exception one
  `internal error while resolving …` line and exit 1 (§19, `tests/test_cli.py`).

### Construction and deferral

- **Exactly two construction modes:** `partial` alone decides whether a marker is built — not the parent, depth or
  position. `!class:Foo` == `!class:Foo()`; `!partial:` / `!lazy:` / `_partial_: true` is the only deferral. A slot its
  class declares deferred stays unbuilt whatever the value says (§5, `tests/test_partial.py`).
- **A `PartialClass` is never auto-flowed, but it IS broadcast into like a `Target`;** an explicit `flow(node)` builds
  it, a mapping at its slot tunes it (§5, `tests/test_deferred_broadcasting.py`).
- **Repeat flows of a deferred marker are cached:** one recipe + one argument set = one object; `random=True`
  re-executes (§24, `tests/test_partial_cache.py`, `docs/targets.md`).
- **A mapping at a slot has ONE dispatch, `broadcast.dict_at_slot_kind`, on every path:** a marker is tuned, a live
  `@configurable` walked into, plain data or nothing assigned, any other live object refused with a location. A
  marker slot written in code tunes through `engine._tune_slot_marker`; composition (`merger.deep_merge`) tunes a
  marker by COPYING it (§15, `tests/test_dict_at_slot.py`, `tests/test_merger.py`).
- **Naming:** `PartialClass` (the marker class), `Partial[T]` (the annotation, subscripted with the interface),
  `partial_param_names`, `_partial_`; discriminate by `marker.partial` (§5).
- **A target may be ANY callable** — a class or a builder function — for markers, `flow()`, `@configurable` and
  `register`; `register()` validates nothing (§2, `tests/test_callable_target.py`).
- **`flow()` calls `solidify()` on what it returns;** `solidify()` is idempotent and takes no arguments. A
  construction that walks a dataset goes in an explicit `initialize()` called from `run()` (§2).
- **Positional arguments of `flow(node, *args, **kwargs)` are runtime-only,** never stored or dumped; an ADDRESSED key
  naming a `*args` parameter is refused (§2, `tests/test_fluid.py`).

### Precedence & broadcasting (`docs/broadcasting.md`)

- **Position is the only precedence.** Every source of a value competes on position; `_yaml_loc` is a diagnostic and
  is never read for precedence; a verdict is call-scoped, never marker state (§3).
- **Producers produce the author's reading order:** an include is pasted at the directive's line, a restated key
  re-anchors at the overlay's position, a dotted line keeps its LINE's position per key, a block-delivered mapping is
  arbitrated at the BLOCK's position (§6, `tests/test_document_order.py`, `tests/test_cross_path_pins.py`).
- **The walk is `broadcast._scan_view`.** A sink never branches on keys or scopes; a new rule is a `_Receiver`
  predicate in `_receiver_for_target`, with a pin. Glob keys (`*`, `**`) are routing metadata and reach no
  constructor, setattr or settled kwarg (§8, `tests/test_scanner.py`).
- **A `**kwargs` constructor accepts everything, and what it RECEIVES follows the addressing:** an addressed key or a
  runtime kwarg is an argument, a bare cascading key a post-init attribute. `broadcast="declared"` closes the list to
  the declared and scanned slots (§3, §22, `tests/test_broadcast_scoping.py`, `tests/test_broadcast_declared.py`).
- **Pass 7 settles, pass 8 builds:** `instantiate` builds every `Target` from its settled kwargs and never re-runs the
  cascade into them; a reference is settled once, in pass 7, and kwargs on it tune the shared referent. Never a third
  reader of the context at construction (§19, §18, `tests/test_instantiate.py`, `tests/test_ref_identity.py`).
- Pins for the whole topic: `tests/test_document_order.py`, `tests/test_broadcast_scoping.py`,
  `tests/test_broadcast_wrapper_override.py`, `tests/test_cross_path_pins.py` and the four `tests/test_*parity.py`.

### `configure()` (`docs/configure.md`)

- **`configure()` = `dumper.to_markers(objects)` → merge the config → `load(until="settled")` → `_apply`.** There is
  no second walker; it finalizes AFTER applying, post-order (§19, `tests/test_configure_via_document.py`,
  `tests/test_configurator.py`).
- `dumpable_kwargs` and `_apply` read a slot the same way: a property-shadowed slot never runs its getter, every
  other slot is read with `getattr`.
- **A marker at a slot holding a live child of the SAME class tunes the child;** a different class is built
  (`tests/test_configure_live_child.py`).

### Paths, search, includes, imports

- **One path grammar, one policy** (`resolver._parse_path_segments` + `_walk_path_segments`); a miss is `PATH_MISS`,
  never `None`. The instance walk (`schema._walk_instance`) WRITES that grammar: dotted segments, never a bracket
  (§34, `tests/test_schema_from_instance.py`).
- **There are no attribute references:** a document key walks structure only, anything else is an import path; a
  walk that leaves structure is refused with the location and the rewrite (§19,
  `tests/test_attribute_refs_removed.py`).
- **One search resolver, `loader.resolve_config_path`,** for the entry and each `include:`. Tests sandbox
  `XDG_CONFIG_HOME`, `XDG_CONFIG_DIRS` and `HOME` and chdir into `tmp_path` (`tests/test_search_paths.py`).
- **`include:` works in every position, and scopes and includes settle by alternating;** a scope block's include is
  never opened unless the block activates (§17, `tests/test_includes.py`).
- **A mapping's further includes are `include-<name>:` keys (§45):** every reader of the directive asks
  `keys.is_include_key`, never `== "include"`. Only the hyphen names one: a key that merely starts with the word is
  a setting. A second plain `include:` is a repeated key, refused (`tests/test_loader.py`; the Rust twin in
  `rust/confluid/tests/parsing_and_parity.rs`).
- **A `pkg://<distribution>/<path>` config is the file that distribution ships,** resolved before any tier and only
  among the named distribution's files (§33, `tests/test_package_includes.py`).
- `import:` is honoured in every mapping position; a failed import warns for any `Exception` (`tests/test_loader.py`).
- **Go to definition (`confluid.locate`) imports nothing on its `locate` path;** only `resolve_target` imports, and
  an include goes through `resolve_config_path` (§37, `tests/test_locate.py`).
- **`resolve_target` answers a definition found BY NAME in the file as it reads now,** never `inspect`'s recorded
  line (the helper outlives edits); a method gone from its class never answers a same-named function; a class renamed
  at run time is found through its own methods, never by what stands on its old line (§43,
  `tests/test_locate.py::test_a_definition_is_found_in_the_file_as_it_is_now`,
  `::test_a_removed_method_never_answers_a_function_of_the_same_name`,
  `::test_a_class_renamed_at_run_time_is_found_through_its_methods`).

### Scopes (`docs/scopes.md`)

- A scope block is a tag or a reserved key with a mapping, activated by `scopes=`; plain dict keys are never scopes.
  An activation that matches nothing declared is refused (§1, `tests/test_scopes.py`,
  `tests/test_undeclared_bare_scope.py`).
- **The splice is the include paste:** `scopes._splice_key` goes through `merger.deep_merge` per key, never
  `out[k] = v` (§17).
- **The three walkers agree on node kinds** (dict, list, `ScopeBlock.contents`, `Fluid.kwargs`):
  `scopes._walk_dimensions`, `scopes._resolve_value`, `loader._process_includes_recursive`. A new kind joins all three.
- **`default_scopes:` is static and keyed-only;** `scopes.default_scopes(raw)` is the one reader and
  `scopes.METADATA_KEYS` the one strip list (§1).

### Interpolation (`docs/interpolation.md`)

- `${...}` dispatches on name shape: an identifier is an environment variable, a dotted or bracketed name a config
  path. Bare `$IDENT` is env-only; `$$` is a literal `$`, collapsed once at the document → objects boundary (§7).
- **A placeholder's fallback is author text, read only on a miss;** `resolver._scan_placeholder` is the one scanner,
  never a regex (§31, `tests/test_placeholder_fallbacks.py`).
- **`${here}` is filled in per file, where the file is parsed** (`resolver.fill_here`, from `loader._load_config_file`
  alone) — never at pass 6, where a pasted include no longer says which file it came from; one left at pass 6 is
  refused (§46, `tests/test_here.py`).
- **Interpolation is pass 6, after expansion, single-pass, and burns in.** Never reorder the passes or add a second
  one; a late-bound slot uses `!ref:` (§7, §21, `tests/test_resolver.py`).

### Schema export and notes (`docs/schema-export.md`)

- **`to_pydantic` builds a model for every legal signature:** a parameter it cannot describe degrades alone. One
  model per class across threads; never widen `_OPAQUE_TOP_MODULES` for a new type (§40,
  `tests/test_pydantic_export.py`).
- **A class met again while its model is built is a `ForwardRef`,** resolved through pydantic's PUBLIC
  `model_rebuild()` only (§29).
- `parse_param_docs` reads Google and NumPy docstrings, MRO-wide (`tests/test_parse_param_docs.py`).
- **A config's notes are a reading of its text, never of its value,** and a class's help is read from its source,
  never by importing it (§35, `tests/test_notes.py`).
- **`sanitize_schema` (`llm_schema.py`) is pure and stdlib-only** and rewrites the advertised schema, never
  server-side validation. A definition referenced more than once is written out ONCE, the later uses a stand-in named
  by its `$defs` key (§39, `tests/test_llm_schema.py`).

### Serialization (`docs/serialization.md`)

- **`dump()` → `load()` rebuilds an identical graph;** every new feature gets a test that dumps and reloads. Every
  value is dumped, also one equal to its default; a target's name comes from the registry (§41,
  `tests/test_dumper.py`).
- **A type's document spelling is `register_dump_spelling`, dump-side only** (§23, `tests/test_dump_spellings.py`).
  `dump(defaults=True)` adds a marker's unstated defaults at emission only (§36, `tests/test_dump_defaults.py`).
  `hydraide` passes neither `qualified` nor `defaults`.
- **`dump_python()` and `dump_key()` read the graph through the dumper, never a walk of their own** (§32, §38,
  `tests/test_python_dump.py`, `tests/test_dump_key.py`).

### Registry, discovery, marks (`docs/discovery.md`)

- Only `@configurable` and `register`-ed callables join the graph; never traverse unregistered library internals.
- **A name maps to a list of entries:** 0 → `None`, 1 → the class, N → `AmbiguousClassError`. `resolve_class` raises
  only with `strict=True`, used where a class is about to be built or settled (§4, `tests/test_duplicate_names.py`,
  `tests/test_registry.py`).
- **`registry.register_class` is the one stamping authority** and **`confluid.marks(target)` the one public read
  surface;** consumer code never reads the `__confluid_*__` dunders. `random` and `constant` exclude each other;
  `broadcast` is the closed `Union[bool, Literal["declared"]]` (`tests/test_task_role.py`). `load_configurables` is
  never called at import and catches `Exception`, never `BaseException` (`tests/test_load_configurables.py`).
- The `@axis=value` selector is parsed by `registry.parse_target_spec` over the five `SELECTOR_AXES`; an unknown axis
  raises; `$key` resolves at flow time. No scope-aware resolution.
- **Taxonomy:** prefer `task=` / `role=`; `register_class` derives `category = f"{task}_{role}"` (an explicit
  `category=` wins). `framework=` is a third axis; `role` and `framework` are stated, never inferred; `group=` is
  presentation only. An untagged class is absent from an index, so a renamed tag silently empties a picker
  (`tests/test_task_role.py`, `tests/test_group.py`, `docs/extending-discovery.md`).
- **Packaged mode:** body slots = scan ∪ `broadcast_attrs` ∪ baked (`confluid-bake`; `--check` belongs in a frozen
  consumer's CI). The cannot-scan warning fires once per class per process (`tests/test_bake.py`,
  `tests/test_broadcast_attrs.py`).

### Reports, errors, public surface

- **`confluid/report.py` is a leaf (stdlib + loggair);** only `ConfigurationReport` and `collect_report` are
  top-level, and every instrumentation site is `if report is not None`-guarded. `materialize()` / `active_context()`
  carry an ambient report into their fresh state and a nested `configure()` adopts it (`docs/report.md`).
- **A top-level key a `!ref:` (pass 7, `engine._report_top_level_read`) or a `${a.b}` placeholder (pass 6,
  `Resolver._report_top_level_read`) reads is used** — only when the value read IS that top-level entry, never when a
  nearer key of the same name answered. `collect_report(report)` continues a given report and never logs its summary
  (`tests/test_report.py::test_a_top_level_key_a_reference_or_a_placeholder_reads_is_used` and the tests after it;
  Rust: `tests/configure_dump_hydraide_schema.rs::a_top_level_key_a_reference_or_a_placeholder_reads_is_used`).
- **An undeclared ADDRESSED key warns and records `unknown-attribute` on both paths;** exempt are a `**kwargs`
  target, a bare key (`unused`, never `failed`) and a declared body slot. `strict_attrs=True` is the only way to
  refuse (`broadcast.refuse_if_undeclared`; it binds `configure()`, and `register()` carries it)
  (`tests/test_report.py`, `tests/test_strict_attrs.py`).
- The contest ledger: a `Candidate` holds a bounded string, never the value; `record_applied` renders the scanner's
  raw tuples only when there is more than one.
- **Every error comes from `confluid/exceptions.py`** and dual-inherits the builtin it replaces (`except ValueError:`
  callers keep working); a new config-content error subclasses `ConfigurationError` and is exported. Builtin
  survivors: the PEP 562 `AttributeError`, the optional-dependency `ImportError`s, `flow()`'s constructor re-raise.
- **Every error about a document names its `file:line:col`:** a helper that raises about a node receives the NODE,
  never the string pulled off it (`tests/test_exceptions.py`, `docs/errors.md`).
- **`confluid/__init__.py` exports the consumer-facing API only.** Front ends call `accepts_key`, `accepts_broadcast`,
  `accepts_any_key` and `declares_key` instead of reading marks or accept-lists; a new gate goes beside them
  (`tests/test_no_broadcast.py`).

### Dependencies, logging, tests, docs

- A new hard dependency needs a reason that holds for an engine-only consumer; an extra's import is lazy, with an
  `ImportError` naming the extra; a package relying on validation or export depends on `confluid[pydantic]`.
- **Log through `from loggair import get_logger`, never stdlib `logging`,** with f-string messages. `caplog` cannot
  see loggair: patch the module's `logger` with a `SimpleNamespace` collector.
- Broadcast diagnostics log at TRACE (`LOGGAIR_CONSOLE_LEVEL=TRACE`); a per-key log site is gated (`if _trace_on:` in
  `broadcast`, `trace_enabled(logger)` elsewhere), since the f-string is otherwise built for every key.
- An autouse fixture (`tests/conftest.py`) restores the registry, the dump-spelling store and the validation policy
  around every test. Every test file passes alone and in any order; no ordering tricks (`test_zz_*`).
- **Each topic page has a runnable twin in `examples/`** that asserts the rule it shows (a directory example that
  must not run in CI has no `run.py`); guides show TAG input and, where the machine form matters, PLAIN output
  labelled as output (`tests/test_docs_links.py`). The sdist carries `CHANGELOG.md` and every `docs/` page the README
  links, named in `MANIFEST.in` (`tests/test_packaging.py`).

## Standing user rulings — do not re-litigate

- **A configuration utility, not a compiler:** one precedence rule and few spellings; an ambiguity gets a located
  refusal or a documented limit, never new precedence machinery.
- **SR16 — the `KEY(VAL)` scope call form is removed.** An activation is `dim` or `dim=value` in every spelling (tag
  suffix, `_scope_` value, `--scope`, `default_scopes:`); anything else is a located `ScopeError`.
  `scopes.parse_scope_arg` is the one splitter (`loader._parse_scope_suffix` delegates); never add a second
  (`tests/test_scopes.py::test_a_malformed_activation_string_is_refused_in_every_spelling`).
- **BC12 — a wrapper shield does not beat a later sweep.** A kwarg on a wrapper block the wrapper does not accept
  shields its subtree only from the sweeps it OUT-POSITIONS; a bare key or `**` rider written after the wrapper wins, in
  both spellings (`tests/test_broadcast_wrapper_override.py`).
- **BC13 — `optimizer: {x: 1}` at a marker-holding slot is refused as ambiguous.** Unless the key IS that node's
  instance name (the kwarg or the constructor-default `name`), the scanner raises a located `ConfigurationError` naming
  `c.optimizer.x: 1` (set an attribute) and `c.optimizer: !class:...` (replace); the root-dotted `optimizer.x: 1` and
  `configure()` alike. Nothing more is built on the precedence engine for it
  (`tests/test_broadcast_scoping.py::test_a_bare_mapping_at_a_marker_slot_is_refused_as_ambiguous`).
- **Zero-arg construction is a recommendation, not a requirement.** Prefer `Cls()` working with every parameter
  defaulted and the value needed to *run* validated where it is used. A class keeping a required constructor parameter
  is NOT a violation: never report, count or track one; suggest the lazy shape only for a new class or a refactor.
- **Clone is removed (§18).** There is no copy marker: independence is a second marker (`<<:` an anchored base), sharing
  is `_ref_` / `${ref:}`. `_clone_` stays in `keys.RESERVED_KEYS` and `clone` in `resolver._MARKER_RESOLVERS` only so
  every spelling is refused with a location — they are not dead entries (the Clone-removal group in
  `tests/test_plain_format.py`).
- **Spellings:** tags are the authoring form, reserved keys the machine form, neither warns and guides show tag input;
  `!lazy:` stays an alias; a string is never parsed as a marker; attribute references are removed (ruling 1b).
- **Position:** a dotted line keeps its LINE's position per key (BC4, option B); a later marker replaces an earlier
  dotted head (PA24); a bare sweep restating an addressed key of a `**kwargs` class takes it to the attribute channel
  (BC14); kwargs on a reference tune the shared referent (option A).
- **Slots:** a mapping never silently replaces a live object; a marker at a slot holding a live child of the same class
  tunes the child; the promotion of a value into a declared-deferred slot logs at DEBUG; repeat flows of a deferred
  marker are cached.
- **The bake is KEPT** — never flag packaged mode as dead surface — and zero-user surface stays until 1.0 (§10): an
  audit that finds a census member unused stops there. Public by design despite no users: the exception hierarchy,
  `configure` / `configure_from_file`, the `ValidationPolicy` knobs, `format_yaml_loc`, `InputSpec` / `OutputSpec`.
- **Dump:** a non-`@configurable` base's attribute is dumped only when the document set it — accepted cost;
  `dump(defaults=True)` is an option of the dump, off by default.
- **Requested behaviours:** every error about a document names its `file:line:col`; a placeholder's fallback is author
  text; `pkg://` configs; an undeclared bare scope activation is refused, an undeclared keyed one stays inert; go to
  definition imports nothing.

## Working on it

- **Tests:** `cd confluid && ../.venv/bin/python -m pytest`; the VS Code client `cd editors/vscode && npm test` (CI's
  Node Tests stage; `npm run test:vscode` runs inside an installed VS Code, a run of your own).
- **Rust gates,** run with the Python gates whenever `rust/` or a shared grammar or doc changes, from `rust/`:
  `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-features`,
  `cargo test`, `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features`, then `cargo run --example
  lifecycle_demo` and `cargo run --example polymorphic_di`.
- **Performance baseline:** `examples/performance.py` and `docs/performance.md` (`CONFLUID_BENCH_PROFILE=1` profiles).
- **Docs name no other workspace project:** every one depends on confluid. Write "a consuming project", "a CLI
  framework", "a visual editor" (`tests/test_no_private_names.py` holds the private names only).
- **Release:** new work opens an `[Unreleased]` CHANGELOG section. Propose the version with its rationale and wait
  for the user's confirmation before tagging; then bump `version` in `pyproject.toml` and push tag `v<version>`
  (`release.yml` verifies and publishes by Trusted Publishing). Order: loggair → confluid → liquifai.
