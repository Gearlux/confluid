# Confluid architecture

The *why* behind confluid's mechanisms. The user-facing documentation
([README](../README.md), the per-topic `docs/*.md`) shows **how to use** each surface; this
document records **why the surface is shaped the way it is** — so a reader who asks "why does
this behave like that?" finds the answer here instead of reverse-engineering it from git
history.

Maintenance rules:

- Every record keeps the five elements **Context → Decision → Consequences → Example → What you
  may change**, undated (see the workspace `AGENTS.md` → "Architecture Decisions Are Documented").
- A change that alters a mechanism updates its record **in the same change**.
- A superseded decision is **deleted**, not archived: whatever it still binds is folded into its
  successor record. History lives in git, not here.

This file is **backfilled lazily**: it starts with the mechanisms whose rationale has actually
been asked for, and a record is added whenever a "why does X behave like that?" question is
answered or the mechanism is touched. A mechanism with no record here is not undocumented —
its rules live in `AGENTS.md` and its usage in the topic guides; it simply has not yet needed
its reasoning written down.

---

## 1. An activation that matches nothing is an error, not the default

**Context.** A keyed scope selects a variant: `--scope task=classification` splices the `!scope:task=classification`
block. Resolution alone is purely positive (`_is_active` compares each block with the activation map), so a value
matching no block is indistinguishable from passing no scope: the unscoped keys apply and the load succeeds. A
consuming CLI that maps a flag onto a scope value has two spellings of one name, the one the user types and the one
the config declares, and nothing compares them. A typo runs the default configuration and reports success; the
failure surfaces later, as artifacts of the wrong variant. The check cannot live in the consumer: it knows what the
user typed, but would have to parse the YAML to learn what the document offers.

**Decision.** Two checks, both raising `ScopeError`.

1. **A keyed activation** (`resolve_scopes` opens with `_check_active_values_are_declared`): an active dimension
   that positive blocks declare, with a value none of them carries, is refused, listing the values that exist. Three
   neighbouring cases stay silent by design:

   | Situation | Outcome | Why |
   |---|---|---|
   | dimension not declared at all | inert no-op | a CLI may pass a dimension unconditionally while a config grows into it (`--framework <name>` on a single-backend config) |
   | dimension not activated | the unscoped keys apply | that is what "default" means |
   | dimension has any `!notscope:` block | every value accepted | a negation is activated by every value except the one it names; both outcomes are meaningful, so nothing can be rejected |

   Omitting the last row breaks negation outright: `task=classification` must activate a
   `!notscope:task=segmentation` block (`tests/test_scopes.py::test_notscope_keyed_active_when_value_differs`).
2. **A bare activation** (`--scope val`) is refused when, after every include is opened and every scope pass has
   run, no block declares the name, no `scope_aliases:` entry names it and no ancestor of a dotted name (`prod` for
   `prod.gpu`) is declared (user ruling). A bare name has no "config grows into it" use: a run with `--scope vla`
   built the default split and exited 0. `scopes.refuse_undeclared_bare_scopes` runs at the end of
   `loader._settle_scopes_and_includes`, which gathers each pass's declarations BEFORE resolving them
   (`scopes.DeclaredScopes`). It cannot be judged on the raw document: a name declared by an active block's own
   include exists only in a later pass. The refusal names the file the document was read from; for parsed input,
   the files its blocks are written in.

`default_scopes: [framework=lightning]` at the top level is the value a KEYED dimension takes when the caller names
none (`normalize_active` fills it per dimension; a caller value wins). Without it, declaring the default meant a
block restating the unscoped keys, only so that the default's name was a legal value. It is read beside
`scope_aliases:` before the scope pass, stripped with it, and goes through check 1, so a typo'd default raises the
same error. It is **keyed only** (a boolean default would be always-on; the refusal names `!notscope:` as the
spelling for "active while unset") and **static**, never a `${...}` value: activation settles before interpolation
([lifecycle](lifecycle.md)).

**Consequences.**

- A "default" variant a consumer names unconditionally must be declared. That cost is the point: the document
  states which variants it supports.
- `discover_dimension_values` reports POSITIVE values only. A dimension declared solely by negated blocks maps to an
  empty set: it is a real dimension a CLI must bind, but naming the negated value would name the one value that does
  not select the block.
- Discovery reads the RAW document (`load(..., until="raw")`): in a loaded document the blocks are spliced away.
- One walker: `_walk_dimensions` returns `(positive values per key, keys carrying a negation)`;
  `discover_dimensions`, `discover_dimension_values`, `discover_boolean_scopes` and check 1 read it. Walkers that
  drift apart make a CLI advertise a dimension flag that block resolution ignores.
- Known limit: a misspelt dimension NAME (`--scope tsk=val`) stays inert, as the first row says.
- `hydraide emit` with no `--scope` emits the defaulted variant.

**Held in the code.**

- A scope block is a tag (`!scope:` / `!notscope:`) or a reserved key (`_scope_` / `_notscope_` with a mapping),
  activated by `scopes=`. Plain dict keys are never scopes.
- `ScopeBlock.dims` is `Dict[str, Optional[str]]`, all of which must match; never back to one key/value pair. The
  wrapper key is inert.
- A list whose FIRST item is a `_scope_` mapping is a scope block (the only way to write a conditional list item);
  the first item is the condition only, and `seq_constructor` builds a NEW `ScopeBlock` per sequence. Never add a
  body key (`tests/test_plain_format.py::test_a_key_beside_the_scope_marker_in_a_list_block_is_refused`,
  `::test_an_anchored_scope_marker_reused_in_two_lists_keeps_each_body`).
- A dimension value YAML reads as a boolean is refused with a quote-it message.
- The three walkers `scopes._walk_dimensions`, `scopes._resolve_value` and `loader._process_includes_recursive`
  agree on node kinds (dict, list, `ScopeBlock.contents`, `Fluid.kwargs`). A new kind joins all three.
- A bare activation of a keyed-only dimension is refused; a dimension that also has a boolean block accepts the bare
  name (`tests/test_scopes.py`, `tests/test_undeclared_bare_scope.py`).
- `scopes.default_scopes(raw)` is the one reader of `default_scopes:`, `scopes.METADATA_KEYS` the one strip list; a
  bare name in it is refused and it is never interpolated (the `default_scopes` group in `tests/test_scopes.py`).

**Example.**

```yaml
default_scopes: [task=classification]     # what a bare load() picks; `--scope task=segmentation` wins
cls: !scope:task=classification
  head: classifier
seg: !scope:task=segmentation
  head: decoder
```

```python
from confluid import ScopeError, discover_dimension_values, load

raw = load("experiment.yaml", until="raw")
discover_dimension_values(raw)          # {"task": {"classification", "segmentation"}}

load(raw, scopes=["task=classifcation"])
# ScopeError: No scope block matches task='classifcation'. This document declares task
# with: classification, segmentation. ...

load("experiment.yaml", scopes=["bogus"])
# ScopeError: No scope block declares 'bogus' (the scopes of /…/experiment.yaml: task=classification,
# task=segmentation)
```

**What you may change.** The messages, not the rules. Each of the three exemptions prevents a real regression, and
narrowing one turns a working pattern into a load-time error for every consumer at once; the keyed exemption of the
bare-name check stays too. A new discovery view belongs on `_walk_dimensions`, never in a fourth traversal.

---

## 2. `flow()` finishes the object, whichever way it arrived

**Context.** Two promises about `flow()` can fail invisibly at the call site and surface somewhere else.

*Auto-solidification.* The contract is "domain code does not trigger solidification by hand; `flow(model)` does it".
`flow()` opens with an idempotency check that returns any already-live object. If the hook ran only after
construction, an object that reached the slot already built (handed in from Python, or built by an earlier pass)
would come back with its lazy state never finalized. Nothing raises; one step later an optimizer flowed with
`params=model.parameters()` gets an empty list, because the backbone `solidify()` builds does not exist. Consumers
then hand-roll the engine's own hook at the call site.

*Runtime injection.* A marker carries kwargs only, because a YAML tag can express nothing else. But a deferred
target may take its inputs positionally: a variadic `Loaders(*loaders, device=…)` has no keyword for them. With a
kwargs-only `flow()` such a slot cannot be deferred at all, so it is constructed inline and every knob beside the
inputs (`device`) is out of reach of the config.

**Decision.**

1. The idempotency return calls `_maybe_solidify(obj)` before handing the object back, so the hook fires whichever
   way the object arrived. `flow(obj, solidify=False)` / `load(..., solidify=False)` (the engine state's
   `suppress_solidify`) leave a live object inert exactly as they leave a constructed one.
2. `flow(obj, *runtime_args, solidify=True, **runtime_kwargs)` threads positional arguments to the call:
   `target(*runtime_args, **merged_kwargs)`. They are runtime-only, never stored on a marker and never dumped: the
   status the runtime kwargs (`params=`, `dataset=`) have.

**Consequences.**

- **`solidify()` must be idempotent** (build once, cache, return the cache) and takes no arguments: a live object
  makes the second call the normal path.
- **`_ctor_params` drops `VAR_POSITIONAL` names.** `inspect.signature` lists `*loaders` under the name `loaders`, so
  a config key of that name would pass the kwarg filter and reach the call as a keyword, which Python rejects.
- **Positional arguments suppress marker memoization,** as runtime kwargs do: they override the stored spec, so the
  result is not the shared object the marker names.
- **A registry-configurable bare type cannot take them:** `flow(MyClass, …)` materializes through a synthesized
  marker so broadcasting applies, and a marker is kwargs-only. It raises `ConstructionError` naming the two ways out.
- **Live objects drop them,** as they drop runtime kwargs. That keeps `flow(slot, train, valid)` safe when a config
  wired a live object into the slot.
- **`configure()` finalizes AFTER applying, never before.** Its walk flows with `solidify=False` and re-fires the
  hook post-order, once the object and its subtree carry the new values: the load path's ordering. Finalizing first
  bakes the pre-configure state, and idempotency keeps it (measured: `configure(m, {"width": 32})` left
  `backbone(width=8)` where the load path builds `backbone(width=32)`). An object solidified before the call keeps
  its built state; fresh derived state after a reconfiguration is the recompute-property convention's job
  (`tests/test_configurator.py::test_configure_applies_values_before_solidify_fires`,
  `::test_configure_does_not_rebuild_an_already_solidified_object`).

**Held in the code.**

- **A target may be ANY callable** (a class or a builder function) for markers, `flow()`, `@configurable` and
  `register`. `register()` validates nothing but carries `broadcast=False`, `broadcast_attrs` and `strict_attrs`.
  Marker-target normalization goes through `broadcast._settability_target`, never inlined
  (`tests/test_callable_target.py`, the D6 pair in `tests/test_cross_path_pins.py`).
- **Solidify:** `flow()` calls `solidify()` on what it returns, the idempotency return included; `solidify=False`
  suppresses it for the subtree. A construction that walks a dataset goes in an explicit `initialize()` called from
  `run()`, not in `solidify()` (`tests/test_fluid.py::test_flow_solidifies_a_live_object`,
  `::test_flow_idempotent_returns_the_same_object_and_refires_the_hook`).
- **Positional channel:** an ADDRESSED key naming a `*args` parameter is refused by
  `broadcast.refuse_if_variadic_name` (called from `engine._apply_post_init_attrs`,
  `engine._apply_mapping_onto_live` and `_MergeSink.unknown`); BARE keys stay exempt; a `**kwargs` name is never
  refused (the positional group in `tests/test_fluid.py`, incl.
  `::test_a_BARE_key_colliding_with_a_variadic_name_still_loads`).

**Example.**

```python
class Loaders:                                  # somebody else's variadic signature
    def __init__(self, *loaders, device=None): ...

@configurable
class Model:
    def __init__(self, width: int = 8):
        self.width, self.backbone = width, None  # the constructor does no work

    def solidify(self):                          # build once, cache, return the cache
        if self.backbone is None:
            self.backbone = build_backbone(self.width)
        return self.backbone

slot: Partial[Loaders] = PartialClass(Loaders, device="cuda")   # the config owns the knobs
flow(slot, train_dl, valid_dl)                                  # the run owns the inputs

model = Model(width=16)                          # never went through a marker
flow(model)                                      # ...still built: parameters() is ready
```

**What you may change.** Do not add a way to STORE positional arguments on a marker. Round-tripping rests on
`dump()` emitting keyword kwargs a tag can carry; a positional argument has no name, so a stored one could not be
dumped, diffed or overridden by key. A target whose positional inputs must come from config gets a keyword.

---

## 3. One precedence rule, in one module

**Context.** Confluid has a single precedence rule: values apply in document order and the last spec wins. Written
twice (once in the engine, merging a document onto markers before construction; once in the configurator, applying
the same document to live objects), it drifted. Four divergences were measured in one day, three of them silent: a
mapping at a declared key was a value on one path and recursed into the marker on the other; a `PartialClass` was
built eagerly on one path; a bare key aimed at a deferred slot was applied to a throwaway; one path had no ordering
at all. Each produced a plausible run: a trainer's `optimizer: {lr: 0.5}` left the code default and trained at the
wrong rate, with nothing raised or logged. The fault is not carelessness: two files had to agree on a rule neither
of them owned.

**Decision.** The rule and its machinery live in ONE module, `confluid/broadcast.py`: the scope tags, the tagged
view, the ordered merge, the child-view splice, the accept-lists and the settability predicates. The layering is

    fluid → state → broadcast → engine → loader

- `broadcast` **builds nothing**: no `flow`, no `_flow_recursive`. That keeps the dependency one-directional, which
  is what lets every path import the module. Code that builds an object belongs in `engine`.
- `state` exists for one reason: the ordered merge reads the ambient `ConfigurationReport` off the engine's
  `ContextVar`, and leaving that state in `engine` would make the two modules import each other.
- The walk itself exists once too (§8), and `configure()` runs the same pass 7 over a marker document (§19).

**Consequences.**

- The divergences above are unrepresentable, not merely fixed. That is the whole return.
- Every moved name that had users is re-exported from `engine`; new code imports from the real home. "Has users" is
  checked across Python, YAML and notebooks alike: a `.py`-only grep once called `env.load_workspace_env` dead while
  a notebook consumed it.
- Merge diagnostics originate in `confluid.broadcast`; a test capturing them patches that module's `logger`.
- **A `**kwargs` constructor accepts everything, and what its CONSTRUCTOR receives follows the addressing:** an
  addressed key (a marker value included) or a runtime kwarg is an argument; a bare cascading key is a post-init
  attribute, and a bare sweep restating an addressed key takes it to the attribute channel (BC14, user ruling). So a
  strict library is never called with whatever the document happens to contain. Who gets the permissive list is
  decided by the person wiring the class up: `register()` carries the same accept-list controls as the decorator
  (`broadcast=False`, `broadcast_attrs=[...]`, `broadcast="declared"`, §22), because a class you do not own is the
  one you cannot fix by declaring parameters.

**Held in the code.**

- **Position is the only precedence.** Every source of a value competes on position; `_yaml_loc` is a diagnostic and
  is never read for precedence (§6).
- An instance-name block matches the constructor-default `name` on load (`broadcast._receiver_for_target`); an
  explicit `name:` or a non-str default opts out
  (`tests/test_broadcast_scoping.py::test_an_instance_name_block_matches_the_ctor_default_name_on_load`).
- A typo'd ADDRESSED key on an unregistered target warns (located) and records `unknown-attribute`; a BARE key
  reaching one is skipped at TRACE. `register()` the class to accept extra keys
  (`tests/test_instantiate.py::test_a_typo_on_an_unregistered_target_is_dropped_AUDIBLY`,
  `::test_a_BARE_key_reaching_an_unregistered_kwargs_target_is_dropped_SILENTLY`).
- The reference-kwarg deferral catch is `ReferenceResolutionError`, never `ValueError`.
- Never feed bare keys to a `**kwargs` constructor
  (`tests/test_broadcast_scoping.py::test_var_keyword_class_receives_every_bare_key`, its BC14/BC15 groups,
  `tests/test_broadcast_declared.py`).
- An addressed LIST at a declared key is a value whatever the annotation; cascade lists stay filtered; the
  same-target guard's drop logs at TRACE (the BC16/BC17 groups in `tests/test_broadcast_scoping.py`).
- Pins for the whole topic: `tests/test_document_order.py`, `tests/test_broadcast_scoping.py`,
  `tests/test_broadcast_wrapper_override.py`, `tests/test_cross_path_pins.py`, the four parity files
  (`test_basic_parity`, `test_names_parity`, `test_parity`, `test_transforms_parity`) and `tests/test_layering.py`.

**Example.**

```yaml
lr: 0.9                              # a document-wide default ...
runnable: !class:Trainer()
  optimizer: !lazy:AdamW(lr=0.5)     # ... overridden per slot below it   -> 0.5
```

Move the bare `lr:` below the block and it wins instead. Four spellings reach that slot (a marker, a mapping, a
dotted key, a class-name block) and all four order identically, on `load()` and on `configure()`, because one
module decides: `engine` imports `_prepare_kwargs` from `confluid.broadcast`, and `configure()` gets there through
`load(until="settled")`.

**What you may change.**

- Not the no-build rule: an import of `flow` into `broadcast` re-creates the cycle and, with it, the pressure to
  keep a second copy of the rule somewhere convenient.
- Do not split the module on the strength of its size. Scope types, predicates and merge engine are not three
  concerns; they are one rule and its vocabulary, and the failure this record prevents came from that rule living in
  more than one place. Split it when a seam appears (a part with its own callers and its own invariants). If the
  module is hard to read, the first move is better ordering and narrative comments within it.
- The AST scan behind post-init slot discovery (`introspect.py`) is a fair target for reduction: it is cached per
  class and cleared per pass, so it is not a hot-path cost, but it reads source at run time and needs the bake step
  in frozen deployments. Explicit slot declarations in new code shrink the reliance; the fallback stays.
- Not the permissive treatment of a `**kwargs` constructor: such a class declares no accept-list, so every bare key
  reaches it, as an attribute.

---

## 4. A registered name may map to more than one class

**Context.** With a flat `name -> class` registry, a second registration under a taken name silently replaces the
first: the displaced class vanishes from every picker, and which one survives depends on import order. Two real
shapes hit this:

- **The same operation per engine:** one name, two implementations (same `category`, different `group`).
- **A library publishing one name in two roles:** several well-known loss functions are exported under identical
  names as a loss and as a metric (same `framework`, different `role`).

"Make the name unique by convention" pushes the problem onto every author and fails for classes you do not own,
which is where the collisions come from.

**Decision.** A name maps to a **list of entries**, and the discriminator is the **full tag tuple**, never one
privileged axis:

    _entries: Dict[str, List[_ClassEntry]]   # name -> registrations, in order
    _by_key:  Dict[str, _ClassEntry]         # canonical dotted key -> entry (unique by construction)

1. **The five reverse indices store entry KEYS, not names.** A name becomes ambiguous at the second registration; an
   index keyed by name would have to be rewritten across five dicts at that moment. An entry key never changes, so
   the ambiguity is resolved on read (`_public_key`: the bare name while it is unique, the dotted key once shared).
2. **`list_classes()` always returns something `get_class()` accepts.** The enumerate-then-look-up idiom rests on
   that; breaking it raises nothing and empties pickers. So the identifier changes shape when a name becomes shared.
3. **A bare lookup of a shared name raises `AmbiguousClassError`,** a SIBLING of `UnknownClassError`, not a
   subclass. Code that catches "unknown" to fall back to an import must not swallow "ambiguous": the first means
   "try something else", the second "say which one".
4. **`dump()` emits the public key.** Always emitting the dotted key was implemented and measured; it trades one
   failure for a more common one:

   | what changed after the config was written | bare name | dotted key |
   |---|---|---|
   | an unrelated package registers a namesake, tags differ | `AmbiguousClassError` (loud, at load) | resolves |
   | a namesake with identical tags | resolves to the namesake; the clobber warns at registration | resolves |
   | **the class moves module** (an ordinary refactor) | resolves | `UnknownClassError` |

   Both spellings are handles into a live registry, not import paths. A class changing module is far more routine
   than an unrelated package claiming its name, and a class defined in a script keys as `__main__.Name`, which means
   nothing to another process. Always-dotted also costs readability in every dumped document.

**Consequences.**

- A config disambiguates without a module path, by a tag selector on the target (`@axis=value`), resolved at flow
  time so it also works for a target nested in another marker's kwargs.
- `key_for(cls)` is computed live, never stamped: a stamp taken at registration would be stale exactly when a
  namesake arrives. The dumper asks it, so a round trip reloads this class and not a namesake.
- **The accepted cost:** a document written while a name was unique holds the bare name; if an unrelated package
  later registers a namesake, that document raises. A consumer that keeps configs for a long time should know it.
- Clobbering is a spectrum: the same class object re-registers silently (a snapshot restore does that on every
  bootstrap), a different class with IDENTICAL tags warns and the last write wins, anything with a differing tag
  coexists.

**Held in the code.**

- Lookup: 0 → `None`, 1 → the class, N → `AmbiguousClassError`. `resolve_class` is non-raising by default;
  `strict=True` only where a class is about to be built or settled (the construction funnels
  `_resolve_target_callable` / `_flow_generic_fluid`, and pass 7's unresolvable-target refusal in
  `_flow_recursive`) and in `locate.resolve_target` (`tests/test_duplicate_names.py`).
- **Per-pass caches key on the target OBJECT** (`broadcast._cache_key`), never a dotted name, so two classes of one
  qualified name never share an entry. A cache registers with `broadcast.register_pass_cache(...)`; the one clear
  site is `broadcast.clear_pass_caches()` (fired by `materialize`, `settle` and `configure()`). Every read is ONE
  `.get()`, with `broadcast._CACHE_MISS` where `None` is a real answer
  (`tests/test_duplicate_names.py::test_same_qualname_classes_do_not_share_an_accept_list`; the X4 group in
  `tests/test_concurrency.py`).
- `register_class` names a class by its OWN `__dict__` mark (`get_class(cls)` reads the same). Registration refuses
  what it cannot name or bind (`ConfigurableDefinitionError`); `@staticmethod` goes above `@configurable`.
  Enumeration iterates `list(...)` snapshots, with no lock. `load_configurables` collects per-entry errors, is never
  called at import, and catches `Exception`, never `BaseException` (`tests/test_registry.py`,
  `tests/test_load_configurables.py`).

**Example.**

```python
@configurable(task="classification", role="loss", framework="torch")
class Hinge: ...

@configurable(name="Hinge", task="classification", role="metric", framework="torch")
class HingeMetric: ...

get_class("Hinge")                 # AmbiguousClassError, listing both with their tags
get_class("Hinge", role="metric")  # -> HingeMetric
```

```yaml
loss:   !class:Hinge@role=loss
metric: !class:Hinge@role=metric
```

**What you may change.**

- Not the discriminator. The two real collision shapes differ on DIFFERENT axes; picking one as "the" disambiguator
  solves half the problem and looks finished.
- Not the sibling relationship of `AmbiguousClassError` and `UnknownClassError`.
- The dump spelling (decision 4) only with evidence that namesake collisions outnumber refactors in practice: the
  table above, not intuition, is what should move it.

---

## 5. Deferral withholds construction, not configuration

**Context.** Some dependencies cannot be built when the config is read, because an argument they need does not
exist yet. The canonical one is an optimizer: it takes the model's parameters, and the model is built by the same
pass. An engine that instantiates everything it finds either constructs it without the argument (the failure lands
far away, at first use) or forces the dependency out of the config, taking every knob beside it (`lr`,
`weight_decay`) with it. So there must be a way to say "this one is built later, by its owner": `!lazy:` in YAML,
`Partial[T]` / `PartialClass(...)` in Python.

The subtlety is what "later" may defer. Deferring configuration looks like the same thing and is not: a marker's
kwargs are a plain mapping, so merging a key into them builds nothing. Conflating the two makes a slot declared in
code, `self.optimizer = PartialClass(AdamW, lr=1e-4)`, unreachable from configuration: every spelling fails, and
the run trains at the hard-coded rate and reports nothing.

**Decision.** Deferral withholds **construction only**. Three rules, load-bearing together:

1. **Nothing auto-builds a `PartialClass`:** not the recursive descent of a materialization pass, not the post-init
   attribute step, not an external deep-flow walker. A `Target` (`!class:`) in the same position IS built; that
   difference is the whole distinction between the two markers.
2. **An explicit `flow()` builds it.** `flow()` means "build this now"; the owner calls it when it has the missing
   piece.
3. **It is configured like anything else.** Broadcast keys merge into its kwargs; a mapping addressed at its slot
   tunes it and never replaces it (§15; a replacing mapping would leave a plain `dict` where an optimizer belongs
   and drop the kwargs set in code); a kwarg set in code is a default and loses to a later document key, as a
   constructor default does.

There are exactly two construction modes: `partial` alone decides whether a marker is built, not the parent, the
depth or the position. `!class:Foo` == `!class:Foo()`; `!partial:` / `!lazy:` / `_partial_: true` is the only
deferral.

**Consequences.**

- The knobs beside the runtime argument stay in configuration: `lr` is tunable from YAML and from a CLI override
  although the object cannot be built yet. A slot's declaration is a promise about timing, not about reachability.
- **Discovery has ONE authority:** `partial_param_names` reports a slot deferred by EITHER signal, a
  `PartialClass(...)` value or a `Partial[T]` annotation, for a constructor parameter and an `__init__`-body
  attribute alike. A signature-only scan makes the annotation decorative in the body.
- **A slot its class declares deferred stays unbuilt whatever the value says** (`!class:` written into it is promoted
  to a deferred marker). The one promotion site is `_apply_post_init_attrs`; the promoted marker keeps `_yaml_loc`
  and merge bookkeeping; it logs at DEBUG (user ruling).
- `solidify()` must be idempotent (§2): an owner may flow the same slot more than once (§24 caches repeat flows).
- The cost: an error in the deferred object's construction surfaces at the `flow()` call, not at load. That is
  inherent, and it is why a deferred target should be cheap to build once its input arrives.

**Held in the code.**

- Never a third mode or a context-dependent build rule (pass 7 already reaches a built node before pass 8 builds
  it). The declared-deferred read is `partial_param_names` in `_flow_target` and on the post-init path
  (`tests/test_partial.py::test_class_into_lazy_default_slot_is_deferred_SILENTLY`).
- **A `PartialClass` is never auto-flowed** (not by `load()`, not by external walkers) but IS broadcast into like a
  `Target`; never re-add an `isinstance(v, PartialClass)` early return in `_resolve_kwarg_value`
  (`tests/test_partial.py`, `tests/test_deferred_broadcasting.py`).
- **Naming:** `PartialClass` (the marker class), `Partial[T]` (the annotation, subscripted with the interface:
  `Partial[Optimizer]`), `partial_param_names`, `_partial_`. Never give the class and the alias one name;
  discriminate by `marker.partial`. `introspect._PARTIAL_CALL_NAMES` matches the call name in SOURCE: a new spelling
  is added there (`tests/test_partial.py::test_one_marker_type_two_modes`,
  `::test_the_body_slot_scan_matches_the_canonical_call_names_only`).

**Example.**

```python
@configurable
class Trainer:
    def __init__(self) -> None:
        self.optimizer = PartialClass(Optimizer, lr=1e-4)   # a default, not a decision

trainer = load("lr: 0.5\nt: !class:Trainer()\n")["t"]
type(trainer.optimizer)            # PartialClass — the pass did NOT build it
trainer.optimizer.kwargs           # {"lr": 0.5} — but it DID configure it
flow(trainer.optimizer)            # ValueError: Optimizer needs params
flow(trainer.optimizer, params=p)  # built, at lr=0.5, when the owner has the model
```

The same marker is fully configured and still unbuildable; only the caller that holds `params` can finish it.

**What you may change.**

- Not rule 1, and specifically not by an early return for `PartialClass` in the kwarg-resolution path. It reads as
  "leave deferred values alone", which is right about building and wrong about configuring: an identical marker then
  behaves differently when written in a document and when created in code. A value that must be left entirely
  untouched is a DIFFERENT marker with a different name.
- Not the asymmetry of rules 1 and 2: automatic walkers skip a `PartialClass`, a direct `flow()` does not. A
  `flow()` that also skipped it would leave no way to build the object.

---

## 6. Position is settled once, and the marker remembers

**Context.** The ordered merge that applies the one precedence rule (§3) runs once per marker, when
`_prepare_kwargs` walks the surrounding context and unrolls the marker's own kwargs at its slot's position. A later
pass exists: the nested-marker broadcast in `engine._resolve_kwarg_value`, which fills markers that never met the
document (a constructor default `Target(Engine, power=7)`, a body slot `PartialClass(AdamW, lr=1e-4)`). Left alone,
it re-applies a bare key over a contest the ordered merge already settled: a specificity tier by another name.

Something must say "this marker's kwargs are already ordered". Reading `_yaml_loc` for that (a marker with a source
location is "authored", one without "a code default") answers wrong for a document that TUNES a code-built marker:
`optimizer: {lr: 0.5}` merges into the code marker and inherits its empty location, so the author's value reads as
a default and loses to any bare key, wherever either sits.

**Decision.**

- An explicit engine flag, `Fluid._order_resolved`, stamped by `_flow_recursive` the moment the ordered merge has
  run for that marker; the broadcast pass skips any key the marker already carries once the flag is set. `_yaml_loc`
  is a diagnostic only.
- A **mapping addressed at a deferred slot** is applied after construction, and a plain dict carries no position. So
  the contest is decided where the ordering is still visible and only its outcome travels (`Fluid._late_bare_keys`:
  per dict-valued slot, the bare keys positioned later than it).
- **A verdict about a mapping at a slot is call-scoped, never marker state.** The scan computes the bare keys a
  block out-positions (`_scan_view`'s `_bare_before`), and it rides on the pass's merged view (`beaten_per_slot`).
  Stamped on the slot's marker, a second `configure()` carrying only a bare key finds that key still "lost" against
  a document it never saw and keeps the first call's value (measured: 77 expected, 50 kept).
- **Whatever produces a document produces the order the author reads.** An `include:` behaves as if the included
  document were pasted into the including one at the directive's line, the "splice at the wrapper's slot" rule
  `!scope:` blocks follow. `loader._splice_includes` cuts the document at the directive's slot, pastes the included
  documents there and folds the segments with `deep_merge`, which re-anchors a restated key at the overlay's
  position: a key written on both sides survives once, at the later position, with the later value.
  `expand_dotted_mapping` does the same for a dotted head (anchored where it was WRITTEN, never appended).

  Both halves are needed. With the directive's position discarded, the including file always wins and a config
  cannot say "these are my fallbacks, let the shared file win". With a base-anchored merge (Python keeps a key's
  original position on assignment), an override written after an `include:` loses to an addressed block inside the
  include, while the same document written flat gives the opposite answer.

**Consequences.**

- Engine bookkeeping lives on the marker (`_order_resolved`, `_late_bare_keys`, `_addressed_keys`): the marker is
  the only thing that survives between the passes that write and read them.
- The guard is load-bearing: disabling it failed 7 tests, including a document-authored marker losing to an EARLIER
  bare key.
- The CANDIDATE set every verdict draws from (which keys can cascade, and where each sits) is the one
  `broadcast._cascade_scalar_positions`: bare keys at their own index, a `'**'` rider's scalar contents at the
  rider's index (§8, D7). The directional reads stay per caller (keys AFTER the slot for `_late_bare_keys`, keys
  BEFORE the block for `beaten_per_slot`).
- With `include:` on line 1 the segment fold reduces to a plain merge of the including file over the included one.
  Elsewhere the directive's position decides, but only for a key set on BOTH sides of it. Measured on the 14
  include-using configs of a reference workspace (directive on lines 2–70): key order changed in all 14, no value
  in any.

**Held in the code.**

- **Producers:** `loader._splice_includes` pastes an include at the directive's line; `deep_merge` re-anchors a
  restated key at the overlay's position; `merger.expand_dotted_mapping` anchors a fresh head where it was written
  and applies every key in ONE pass in document order, both branches symmetric. A later marker REPLACES an earlier
  dotted head (PA24, user ruling) (the position group in `tests/test_merger.py`, incl.
  `::test_the_two_orderings_DISAGREE`;
  `tests/test_document_order.py::test_a_later_marker_replaces_an_earlier_dotted_head`).
- **A dotted line on a marker's kwarg keeps the LINE's position, per key** (BC4, user ruling, option B: never move
  the whole marker). `expand_dotted_mapping(stamp_positions=True)` (top level only) stamps it,
  `fluid.dotted_positions_of` reads it, `_dotted_protected` gates by the delivering top-level key, and `dump()`
  re-emits it as a dotted line (`_reemit_dotted_positions`) (the BC4 group in `tests/test_document_order.py`;
  `tests/test_hydraide.py::test_a_dotted_kwarg_position_survives_the_emit_round_trip`).
- **A block-delivered mapping is arbitrated at the BLOCK's position.** At a slot holding a marker,
  `_MergeSink.dict_at_slot` stamps every kwarg the block writes, at every depth (`_stamp_block_positions`, the BC4
  stamp). At a slot holding no marker, the sink records `beaten_per_slot` and pass 7's `_view_for` narrows that slot
  only (children see the un-narrowed view). `_late_bare_keys_per_slot` still serves a marker's own dict kwargs and
  the post-init tune; deleting either half is wrong (the C2 and BC1 groups in `tests/test_cross_path_pins.py`;
  `tests/test_document_order.py::test_a_second_configure_is_not_bound_by_the_first_ones_verdict`).
- The engine fields on `Fluid` are read through `fluid.addressed_keys_of` / `is_order_resolved` /
  `late_bare_keys_of`, never a bare `getattr`, so each default is written down once.

**Example.**

```yaml
lr: 0.9                                  # earlier bare key ...
opt: !lazy:torch.optim.AdamW(lr=0.5)     # ... loses to the later own kwarg -> 0.5
```

Swap the two lines and the bare key wins. Without the flag, the broadcast pass would apply `lr: 0.9` in BOTH
orderings. The composition rule, with the same two files in the two include positions:

```yaml
# base.yaml       # main.yaml, include FIRST     # main.yaml, include LAST
lr: 0.1           include: base.yaml             lr: 0.3
Stage:            lr: 0.3                        s: !class:Stage()
  lr: 0.2         s: !class:Stage()              include: base.yaml
                  # -> s.lr = 0.3                # -> s.lr = 0.2
```

**What you may change.**

- Never let `_yaml_loc` gate precedence: diagnostics drift toward absence (a merged, tuned or hand-built marker
  legitimately has no location), and absence must not mean "default".
- Never persist a slot verdict on a marker that outlives the call: it would outlive the document that produced it.
- No merge helper may reinstate base-anchored positions: if a mechanism produces a document, its key order is a
  precedence decision, and it must be the author's reading order.

---

## 7. Interpolation burns in — at load, for every spelling

**Context.** `${...}` interpolation runs at load time for plain mapping and list values. A resolver that returns
every Fluid whole leaves a placeholder written inside a `!class:` / `!lazy:` tag's mapping body as the literal
string, silently, on every path: the same `${DATA_ROOT}` gives one answer in a plain mapping and another in the
kwargs of the marker beside it, and the marker body is the spelling the docs recommend.

**Decision.** The load-time resolver pass walks a marker's kwargs too (`Resolver._interpolate_fluid_kwargs`),
**text-only** and **in place**, and the substituted value **burns in**. Rejected:

- *Flow-time (late-bound) substitution:* it breaks the single-pass contract and makes a value depend on WHEN a
  deferred slot is built (an environment change between load and the owner's `flow()` changes the run). The
  late-binding channel exists: `!ref:` to a plain key.
- *A full settle of the kwargs:* it would resolve `Reference` fluids eagerly, changing when deferred values bind.
  Only text is substituted; a `Reference` stays late-bound.
- *Copy-on-write kwargs:* marker identity is load-bearing (the flow memo and `!ref:` sharing key on `id()`), and a
  naive copy of a marker reached twice splits the one-marker-one-instance guarantee. `_expand_block_keys` already
  extends marker kwargs by reference.

**`$$` is the literal-`$` escape.** Burn-in makes a dumped `$NAME` re-interpolate on reload, which breaks the round
trip. So `dump()` emits every `$` as `$$`, values and mapping keys alike (a representer cannot tell them apart), and
loading collapses `$$` to `$` ONCE, at the boundary where the document becomes objects: `engine.collapse_escapes`
in `instantiate` (keys and values, any depth, marker kwargs included) and in `configure()` after its settle. Pass 6
leaves `$$` exactly as written (each side of a `$$` split interpolates on its own and the parts are re-joined with
`$$`). A collapse during interpolation makes the document stage non-idempotent:
`load(load(x, until="document"))` re-expands a `$NAME` the first call just un-escaped. `hydraide.emit` collapses the
settled tree before `dump()`, which escapes every `$` again, so the emitted file carries `$$`.

**Consequences.**

- `dump()` emits the substituted value, so a reload in a different environment reproduces this run: reproducibility
  over freshness, by design. A deferred `!lazy:` slot flowed later sees the load-time value.
- A hand-built marker passed through `load()` gets its kwargs rewritten in place; a template reused across
  environments keeps the first environment's values (accepted as exotic).

**Held in the code.**

- `${...}` dispatches on name shape: an identifier is an environment variable, a dotted or bracketed name a config
  path. Bare `$IDENT` is env-only, read after the `${...}` pass, on author text only (substituted text is never
  re-scanned). Bare `{key.path}` is deliberately not supported.
- Never collapse `$$` in the resolver; never add a dump parameter for it.
- **Interpolation is pass 6, after expansion (§21), single-pass, and burns in.** Do not reorder the passes and do
  not add a second interpolation pass (`tests/test_resolver.py`, `tests/test_load_stages.py`,
  `tests/test_loader.py::test_config_key_interpolation_end_to_end`).

**Example.**

```yaml
run: {name: exp42}
opt: !lazy:Sink()
  out_dir: "${DATA_ROOT}/${run.name}"    # substitutes at load; construction stays deferred
```

`dump()` of the loaded marker emits `/store/exp42`: changing `DATA_ROOT` and reloading the dump reproduces the
original run.

```python
doc = 'cmd: "echo $$HOME"\n'
load(doc, until="document")                       # {'cmd': 'echo $$HOME'}  — and again on its own output
load(doc)                                         # {'cmd': 'echo $HOME'}
dump(load('j: !class:Job {cmd: "echo $$HOME"}\n')["j"])   # cmd: echo $$HOME
```

**What you may change.** Not to a full settle of the kwargs, and not to flow-time substitution (it re-opens the
two-answers problem as a when-you-flow dependence). A memoized-copy variant (one copy per marker per pass,
preserving aliasing) is an acceptable refinement if in-place mutation of hand-built templates ever bites in
practice.

---

## 8. One scanner — the walk exists once

**Context.** §3 unifies the precedence rule's VOCABULARY: one module for the scope tags, the tagged view and the
accept-lists. That is not enough. With the vocabulary shared, the marker path and the live-object path still each
wrote their own walk: the block-consumption ladder existed twice, and five cross-path differences accumulated within
a week (a routing-hoist merge condition, a list value tuning deferred slots on one path only, the Fluid
self-broadcast guard missing on one path, two grammar differences nobody had decided). Nothing but memory told the
deliberate ones from the drift.

**Decision.** The walk exists once. `_scan_view` owns the main loop, the five-branch `_consume` ladder, own-kwargs
consumption and position bookkeeping; it emits every gate outcome to a sink in document order (the last emission
per key wins, which IS the precedence rule). What the walk may ask about the node consuming the view is confined to
two seams:

- a **receiver** (`_Receiver`), built ONLY by `_receiver_for_target`: every gate the walk consults is a named
  predicate on it (`accepts_value` / `dict_slot` / `own_dict_routes` / `skip_bare_value`), so a new rule is a new
  predicate, not a branch in the walk;
- a **sink** (`_MergeSink`), an effect writer only. A sink may not grow branches on keys or scopes.

There is one driver: `configure()` turns its live objects into a marker document and runs the same pass 7 (§19), so
there is no live-object receiver or sink, and "cross-path" is not a dimension. `tests/test_*_parity.py` and
`tests/test_cross_path_pins.py` are BEHAVIOUR pins of the one path.

Dispatch is a visitor, not a stream of decision objects: a 2,500-marker pass emits tens of thousands of decisions,
and a method call costs what the closure call it replaced did. The scanner was proven equal to the two walks it
replaced by replaying a verbatim copy of them against every invocation captured over an 18-document corpus; the
copy was then deleted, because a retained reference would be a second copy of the rule.

**Consequences.**

- A divergence in the WALK is unrepresentable. A divergence in a predicate is one function in one diff.
- Receivers are cached per pass (a receiver is a pure function of spelling × target × instance name), so 2,500
  same-class markers build about one.
- **D5 (ruling): rider content aimed at a declared deferred slot reaches it, whichever value shape.** A
  glob-delivered mapping (`'**.optimizer.lr': 0.01`) and a glob-delivered scalar (`'**.lr': 0.01`) both tune the
  slot, gated by the NoBroadcast opt-outs like every cascade form (the receiver's `dict_slot` predicate admits a
  gated dict at a DECLARED key). Pinned as a spelling matrix in `tests/test_cross_path_pins.py`.
- **D6 (ruling): a function-OBJECT target is introspected as itself, everywhere.** Every site that turns
  `marker.target` into the thing to introspect goes through `broadcast._settability_target`. Inlined copies degrade
  a plain callable to `None` (`resolve_class` is string/type-only), so a code-built `PartialClass(builder_fn, …)`
  slot runs the cascade with NO NoBroadcast gates while the public `accepts_broadcast` says the key is refused (the
  D6 pair in `tests/test_cross_path_pins.py`).
- **D7 (ruling): a `'**'` rider is a bare delivery and orders by ITS document position.** The verdict reads the one
  candidate set `broadcast._cascade_scalar_positions` (§6). A verdict that keeps bare top-level keys only never sees
  rider contents, and a slot-addressed mapping then always wins (the rider matrix in
  `tests/test_document_order.py`).

**Held in the code.**

- **The walk is `broadcast._scan_view`.** A new rule is a `_Receiver` predicate in `_receiver_for_target`, with a
  pin. `_View` carries per-key `_KeyScope` tags: `copy()` / `update()` keep them, `dict(view)` / `{**view}` flatten
  them (root document only) (`tests/test_scanner.py`).
- Glob keys (`*`, `**`) are routing metadata: they never reach constructor kwargs, setattrs, `__confluid_kwargs__`
  or settled marker kwargs. The scoping grammar is in [broadcasting](broadcasting.md).

**Example.**

```python
# the ONE walk, one composition (broadcast._prepare_kwargs, report lines left out)
def _prepare_kwargs(cls_name, own_kwargs, parent_context, target=None, self_obj=None, self_key=None):
    receiver = _receiver_for_target(cls_name, own_kwargs, target)
    sink = _MergeSink(receiver.cls_name, target=target or cls_name, self_obj=self_obj)
    _scan_view(parent_context, receiver, sink, own_kwargs=own_kwargs, self_obj=self_obj, self_key=self_key)
    return sink.merged
```

**What you may change.** Not the sink rule: the moment a sink branches on a key name or a scope, the rule has two
homes again. A new gate is a new receiver predicate with a pin. The child-view splice (`_splice_kwargs_at_slot`)
stays a thin composition over the shared primitives `_merge_rider` / `_merge_routing` / `_spent_at_boundary`, never
a mode-flagged function.

---

## 10. Unexercised surface is kept until 1.0 — the census ruling

**Context.** A consumer sweep (every project of a workspace that depends on confluid; `.py`, `.ipynb`, `.yaml`)
found a set of published, documented, pinned features with zero live users. Each dead-surface audit re-greps them,
re-flags them, and someone re-litigates. One of them, the bake machinery, earned its own keep-ruling (`AGENTS.md` →
"Standing user rulings") so that the next audit stops at the why. This record does the same for the whole census.

**Decision.** The unexercised surface is KEPT, classified three ways, and reviewed as a set at the 1.0 boundary,
where "pre-1.0 minors may break" expires and keep-or-prune becomes a compatibility commitment either way.

| Tier | Members | Why kept |
|---|---|---|
| **Escape hatches** — the value is existence, not usage | `!notscope:`, `NoBroadcast[T]`, `broadcast=False`, `capture=False` | the default posture (cascade on, capture on, positive scopes) is safe only while the opt-out exists; `!notscope:` also defines the declared-value check's third exemption (§1) |
| **Awaiting their consumer** | `@axis=value` / `$key` selectors, `eager=` | built for recurring situations (a real registry collision in a config; the next plain-constructor class); the first real user activates them |
| **Review at 1.0** | `${dotted.key}` config-path interpolation, `strict_typing=` | no escape-hatch or consumer-in-waiting argument on file; if still unused when 1.0 approaches, these are the prune candidates |

**Consequences.** An audit that greps a census member and finds zero users STOPS HERE: a new finding needs new
evidence (a defect, a drift, a maintenance cost that materialized), not a re-run of the same grep. New zero-user
surface does not join the census silently: it needs its own entry with a tier and a reason, added when it ships.

**Example.** A census hit in an audit report:
`!notscope:` — zero configs → census tier "escape hatch" (§10) → no finding.

**What you may change.** The tier of a member, with evidence (a shipping user moves a member out entirely). The
trigger may move, but a trigger must exist: an open-ended "someday" is how the census rots back into per-audit
re-litigation.

---

## 11. Two spellings, one IR — the plain-YAML format

**Context.** Confluid's object graph rides custom YAML tags (`!class:` / `!lazy:` / `!ref:` / `!scope:`). Tags are
compact and carry a source location for free, but they make the document unreadable to anything that is not
confluid: `yaml.safe_load` on `!class:MLP` raises `ConstructorError`. Every external consumer (`yq` in a CI script,
a schema-aware editor, a diff viewer, a linter) is locked out, and so is anyone arriving from a config system whose
files are plain YAML. The tag grammar also has a trap: YAML ends a tag at whitespace, so `!class:Model(a=1, b=2)`
parses to a target literally named `Model(a=1,`, which must not load with both kwargs silently dropped.

**Decision.** A second spelling that is ordinary YAML, using reserved mapping keys: `_target_` / `_partial_` for
construction, `_ref_` for references, `_scope_` / `_notscope_` for conditional blocks (`_target_` and `_partial_`
reuse the wider ecosystem's vocabulary). Tags are the AUTHORING form, reserved keys the MACHINE form `hydraide`
emits (§19); both are first-class input, neither warns, and they mix in one file (user ruling).

- Both spellings produce **the same Fluid markers**. The reserved-key path is a parse-time conversion at one site,
  `loader._reserved_to_marker`; includes, scopes, interpolation, broadcasting, flow, `configure()` and `dump()`
  cannot tell which spelling produced a marker.
- The conversion rides the **default mapping tag** and decides from the YAML NODE's key names
  (`loader._node_key_names`), constructing no values. A mapping with no reserved key goes straight to PyYAML's own
  constructor, so the ordinary path keeps its performance and its alias and recursion behaviour. A converted marker
  is stamped with its node's source location.
- "Key names" are the names the node CARRIES: the read sees through merge keys (`<<:`), followed through the node
  graph. Reading literal keys only makes `derived: {<<: *base}` (the standard many-variants-of-one-node idiom) load
  as an inert dict holding a literal `_target_`.
- **A malformed marker is a located `ConfigurationError`, never degraded data,** in both spellings.
- **A string is never parsed as a marker (user instruction).** A value starting with a marker prefix is refused,
  naming the unquoted tag and the reserved-key form.

**Consequences.**

- A confluid config can be plain YAML, testable in one line: `yaml.safe_load(doc)`.
- YAML's own reuse machinery applies to markers: anchors and `<<:` compose with `_target_` without a confluid
  spelling. Anything that widens the opt-in test keeps two properties: it constructs no values, and it identifies a
  merge key by PyYAML's merge TAG (a quoted `"<<"` is an ordinary string key and stays data).
- `${ref:…}` / `${env:…}` join `${...}` as resolver-style placeholders. They are checked before the dotted-name
  test, because `oc.env` contains a dot and would otherwise route to a config-key lookup.
- A reference must be a whole value: `"pre-${ref:x}-post"` raises; it never stringifies an object into a
  plausible-looking value.

**Held in the code.**

- The Fluid family is the only in-memory marker form; there is no dict marker. Code synthesizing a marker builds
  `Target(name)` and then `.kwargs.update(...)`.
- Tag constructors are registered once on `loader.ConfluidLoader`, never on the global `yaml.SafeLoader` (that would
  hand markers to every library's `safe_load`); `resolver.parse_value` stays on plain `yaml.safe_load`
  (`tests/test_loader.py::test_global_safe_loader_stays_clean`).
- A behaviour reachable from one spelling only is a bug in that spelling. The one asymmetry: `_scope_` takes a
  mapping, so it can carry several dimensions (`tests/test_plain_format.py::test_both_spellings_agree`,
  `::test_the_two_spellings_can_be_mixed_in_one_document`, `::test_neither_spelling_warns`).
- No reserved-key branch in `scopes`, `broadcast`, `engine`, `configurator` or `dumper`. `_node_key_names` sees
  through `<<:` by the merge TAG, handles `<<: [*a, *b]` and chains, and keeps `seen: Dict[int, node]` against
  self-merges; never simplify it back to a comprehension (the merge-key group in `tests/test_plain_format.py`).
- Malformed-marker refusals: `_refuse_degrading_tag_shapes`, `_parse_inline_kwargs`,
  `_refuse_reserved_keys_in_tag_body`; key shapes are §27. A directory or a non-UTF-8 file at a config path is a
  located error too, never a raw `IsADirectoryError` / `UnicodeDecodeError` (the malformed-marker group in
  `tests/test_plain_format.py`; `tests/test_loader.py::test_a_directory_is_refused_as_not_a_config_file`;
  `tests/test_cli.py::test_hydraide_prints_one_line_for_an_undecodable_file_and_for_an_engine_defect`).
- `_partial_` pairs with `_target_` only; the check sits in `_reserved_to_marker` right after the discriminator is
  chosen, before the per-discriminator branches. Never move it into a branch. It is parse-time: an inactive scope
  block still raises (the P10 group in `tests/test_plain_format.py`).
- The string refusal matches `resolver._STRING_MARKERS_ALL` (exact prefixes, never a bare `!`); `flow()` of a string
  passes it through; the message carries no `file:line` because a scalar has none. Never re-add a string parser
  (`tests/test_loader.py::test_a_marker_written_as_a_quoted_STRING_is_refused`,
  `::test_an_ordinary_value_starting_with_a_bang_is_untouched`,
  `tests/test_resolver.py::test_a_marker_written_as_a_string_is_refused_at_every_depth`).
- No tag warning, no tag → plain migration tool, no spelling scan of examples in either direction. `!lazy:` stays
  an alias.
- **The one codemod is `confluid.spelling.to_tags` (plain → tags).** It edits LINES (comments survive); what it
  cannot convert is reported as a `Finding`, never guessed; `convert_file` writes only when
  `hydraide.emit(before) == hydraide.emit(after)` under every declared scope activation. Generated documents (a
  `dump()`, a run's `final.yaml`) are never converted (`tests/test_spelling.py`).

**Example.**

```yaml
seed: 7                              # broadcasts into both nodes below
trainer: &base
  _target_: Trainer
  model: {_target_: MLP, hidden: 32} # built during load()
  optimizer:
    _target_: SGD
    _partial_: true                  # never auto-built; flow(slot, params=…) later
    lr: 0.5

sweep:                               # YAML's own reuse, no confluid spelling
  <<: *base                          # a Trainer marker, like the literal keys
  seed: 9                            # the node's own key beats the merged one
```

```python
yaml.safe_load(doc)          # works — this is ordinary YAML
load(doc)["trainer"].seed    # 7
```

**What you may change.** Which keys are reserved, while they stay namespaced in the `_x_` form that no real
parameter name occupies (their names live in `confluid.keys`, §30). Not the invariant that both spellings converge
on one IR.

---

## 12. One slot enumeration, six projections

**Context.** Six readers ask "which slots does this target have": the broadcast accept-list (may a key land here at
all), `engine._ctor_params` (constructor argument or post-init setattr), `broadcast.declares_key` (does the target
NAME this key), `schema.input_specs` (the I/O contract a GUI renders), `schema.get_hierarchy` (the dotted paths a
CLI builds flags from) and `to_pydantic` (the validating model every AI surface reads). When each walks the
signature itself, with its own "minus `self`/`cls`" filter and its own parameter-kind exclusions, they disagree.
Measured on one class, five different answers:

| reader | answer |
|---|---|
| accept-list | `['head', 'loaders', 'lr', 'pos_only']` |
| `_ctor_params` | `['lr']` |
| `input_specs` | `['pos_only', 'lr']` |
| `get_hierarchy` | `['loaders', 'lr', 'pos_only']` |
| `to_pydantic` | `['head', 'lr', 'pos_only']` |

Some of that is defect, not difference: `loaders` is a `*args` name, which can never be passed by keyword, yet
`get_hierarchy` published it as a CLI flag Python rejects at the call. None of it raises. It produces a form with a
missing field, a flag that does nothing, a schema that omits a knob.

**Decision.** One enumeration, `introspect.slots(target) -> tuple[Slot, ...]`, returning rich records (`name`,
`kind`, `annotation`, `default`, `source`, `owner`) in signature order. A reader keeps its difference as a
**projection**, never a private walk:

- **over kinds** (`slot_names(target, {...})`). Only a kind excludes a slot, never a name: a name filter drops an
  ordinary parameter literally named `args` from the model, and `extra="forbid"` then refuses the legal call.
- **over owners.** `Slot.owner` is the MRO class that declared a body slot, because two readers want different MRO
  scopes, which a name set cannot express:

  | reader | scope | why |
  |---|---|---|
  | accept-list | whole MRO | a bare key may legitimately set a framework base's `self.training`; the engine subtracts those later (`_get_parent_attr_blacklist`) |
  | `to_pydantic`, `get_hierarchy`, `dump()` | `@configurable` owners only | otherwise every model in a framework class tree grows `training` / `prepare_data_per_node` fields no config should set; unfiltered, `get_hierarchy` put twelve internals of a framework base class into a CLI's `--docs` as options |

- **The annotation is resolved once, in the enumeration,** for body slots too (`self.run_name: Optional[str]`), so
  no reader runs its own AST scan for types. Measured: 74 µs for a class with ten annotated slots, cached per class
  per pass, against a 278 ms materialize. Lazy resolution was rejected for that ratio: it would make `Slot`
  something other than a plain NamedTuple.

A shared NAME-SET helper had been rejected before, on three objections: the dumper needs ORDERED parameters, the
accept-list needs its `**kwargs` → `None` sentinel, schema needs rich parameter metadata. Each is about the return
type of a name-set helper; none is about the enumeration underneath, and rich records answer all three.

**Consequences.**

- **Three answers, one per question asked:** what is configurable at all (accept-list, `to_pydantic`), what the
  signature declares (`input_specs`, `get_hierarchy`), what the constructor can take (`_ctor_params`). A reader may
  differ, but only on purpose.
- **`var_positional` is not a slot anywhere:** a bare key matching a `*args` name lands nowhere. `positional_only`
  is deliberately settable: it falls through to a post-init `setattr`, on `load()` and on `configure()` alike.
  `var_keyword` makes the accept-list `None` (accept everything) and is never a declared name.
- **`slots()` reports a name ONCE,** letting the signature claim it. `body_slot_names()` is the sibling projection
  for "what does the body assign": `self.model = model` is a parameter and a body assignment, and the accept-list
  unions them.
- **The packaged-mode warning fires from the accept-list,** not from the body scan: `introspect` has no logger, and
  the accept-list is where an unscannable `__init__` has its consequence (post-init slots absent from that set).
- **The cache (`introspect._slots_cache`) is declared in `introspect` and registered from `broadcast`:**
  `introspect` imports only the stdlib and `confluid.exceptions`, while `broadcast` owns the one per-pass clear (§4).
- `_classify_annotation` peels `Annotated` first, because `slots()` resolves hints WITH extras; without the peel a
  range-marked container parameter classifies as `None` and not as its container kind.

**Held in the code.**

- Projections: `pydantic_export._FIELD_KINDS`, `dumper._DUMP_KINDS`; the agreement table pins every reader's set
  (`tests/test_introspection_agreement.py`, incl.
  `::test_a_param_literally_named_args_or_kwargs_is_a_slot_for_EVERY_reader`).
- A class with no `__init__` anywhere declares nothing (`slots()` skips `object.__init__`). `scan_init_body` unpacks
  tuple, list and starred targets; `for self.i …` and `with … as self.x` stay invisible ON PURPOSE (a counter or a
  resource is not a setting) (the I1/I3 groups in `tests/test_introspect.py`).
- The class-attribute scan: a public class attribute is a slot whatever its value (`None`, an assigned callable).
  Invisible: a method defined in the class body, a `functools.cached_property`, a `__slots__` descriptor (the body
  scan claims that name). A body slot assigned a literal carries it as `Slot.default` (the N-tail group in
  `tests/test_introspect.py`;
  `tests/test_strict_attrs.py::test_strict_accepts_a_none_valued_and_an_assigned_callable_class_attr`;
  `tests/test_dumper.py::test_a_slots_class_round_trips_its_body_slot`;
  `tests/test_all_gaps.py::test_get_hierarchy_reports_a_literal_body_slot_default`).
- A new body-slot reader chooses its `owner` filter explicitly, never a second walk
  (`tests/test_pydantic_export.py::test_a_non_configurable_bases_body_slots_never_become_schema_fields`,
  `::test_slot_owner_names_the_declaring_class`, `::test_body_slot_ANNOTATIONS_reach_the_generated_model`).
- `broadcast._get_param_kinds` classifies `slots()` annotations, so an annotated body slot takes a dict or a list
  like a constructor parameter
  (`tests/test_broadcast_robustness.py::test_param_kinds_reports_an_annotated_body_slot`,
  `tests/test_parity.py::test_an_addressed_list_at_an_annotated_body_slot_lands_on_the_LOAD_path`).
- **`introspect.init_callable(target)`** answers "whose signature governs the call": a class's `__init__`, any
  other callable itself. Never read `target.__init__` (a function's is `object.__init__`, which accepts everything)
  (`tests/test_callable_target.py`).

**Example.**

```python
from confluid.introspect import slot_names, slots

for slot in slots(Trainer):
    print(slot.name, slot.kind, slot.source)
# lr       keyword        signature
# loaders  var_positional signature      <- named, but addresses nothing
# head     body_slot      body_scan

# each reader states its rule as a kind set, not a re-derived filter
slot_names(Trainer, frozenset({"keyword", "var_keyword"}))   # what the constructor can take
```

**What you may change.** Which kinds a reader projects, and which owners: those are the knobs, each pinned with its
reason in `tests/test_introspection_agreement.py` and `tests/test_pydantic_export.py`. Not the invariant that every
reader reads ONE enumeration: private walks are what produced five answers, and the pins make the next change to a
projection a visible diff, not a sixth answer.

---

## 13. The opt-out is structural, not a marker

**Context.** A class had two ways to say "this is not a config knob". One was structural: a setter-less `@property`
is derived state, and every reader skips it. The other was a marker, `@ignore_config`, checked at seven separate call
sites. Two mechanisms answering one question is the shape §12 exists to prevent, and they had drifted: the slot
enumeration skipped a marked class attribute without claiming its name, so the body-slot loop behind it re-admitted
the name. `accepts_key(cls, "scratch")` answered `True` while the engine discarded the value, with no warning and an
empty `report.failed`. Measured before deciding: of 275 registered classes in the consuming projects, 0 used the
marker; its one occurrence was a documentation example on a read-only property, where it was a no-op.

**Decision.** There is no exclusion marker. The structural rules are the opt-out: a read-only `@property` for derived
state, a leading underscore for private state. The marker was deleted without a deprecation shim: a shim would have to
keep "working", which here means preserving a predicate that lies. Before 1.0 a loud `ImportError` costs a consumer
one line; a silent shim costs a discarded config value.

**Consequences.**

- `from confluid import ignore_config` raises.
- The exclusions are properties of the declaration itself, so the readers of §12 cannot disagree: there is no stamp
  for one reader to honour and another to miss.
- A class attribute shadowing a body slot behaves as written: the key lands.
- `to_pydantic` has no way to suppress a declared constructor parameter. A declared parameter is always a field,
  which is what a model of the constructor should say: a read-only property of the same name shadows the instance
  attribute after construction, not the argument. Body slots are still filtered by the property rule.

**Example.**

```python
@configurable
class Cache:
    def __init__(self) -> None:
        self.scratch = None          # a body slot: an ordinary knob

    @property
    def size(self) -> int:           # read-only: derived, never a knob, no marker needed
        return len(self._entries)
```

```yaml
cache:
  _target_: Cache
  scratch: /tmp/mine   # obj.scratch == "/tmp/mine"
  size: 99             # warned about, and the property keeps computing its own value
```

**What you may change.** Which structural properties exclude a slot (a setter-less property is derived state, a
leading underscore is private): these are rules a reader projects, each pinned in
`tests/test_introspection_agreement.py`. What must not come back is an exclusion marker whose answer the accept-list
and the engine can disagree about. A "settable via config but hidden from display" need has to be honoured by the
display enumerators and the accept-list in the same change.

---

## 15. A mapping at a slot means ONE thing, decided by what the slot holds

**Context.** `engine: {power: 50}` addressed at a slot had four outcomes, depending on which path resolved it and
what sat in the slot. The configure path had three arms (marker → tune, live configurable → recurse, else → assign);
the load path had two (marker → tune, else → assign the raw dict). So a live child, the simplest class shape
`self.engine = Engine(-1)`, was replaced by the override dictionary itself: one document answered
`dict {'power': 50}` through `load()` and `Engine 50` through `configure()`. A nested `_target_:` recipe at a
constructor-parameter slot was clobbered by a class-block override the same way.

**Decision.** One classifier, `broadcast.dict_at_slot_kind(existing)`, answers for every site:

| kind | the slot holds | effect |
|---|---|---|
| `"marker"` | a `Target` (a `PartialClass` included) | tune it (`tune_marker`) |
| `"configurable"` | a live `@configurable` instance | walk into it (`engine._apply_mapping_onto_live` on the load path, `configure()`'s own recursion on the live path) |
| `"assign"` | plain data or nothing | the mapping IS the value |
| `"opaque"` | any other live object, an unresolved `Reference` included | a located `ConfigurationError` |

The refusal is a user ruling: never silently replace an object with a dictionary. The classifier reads
`vars()`-sourced values and the CLASS mark only, so no property getter runs.

A marker written in code is what a slot holds too, in both code spellings: a body slot
(`self.optimizer = PartialClass(...)`) and a constructor default (`optimizer: Partial[Adam] = PartialClass(Adam, …)`).
Pass 7 never sees either (they are not in the document), so both tune at ONE engine site, `engine._tune_slot_marker`
(tune a copy, then apply the bare keys the document ordered after the slot): post-init for a body slot, before the
constructor call for a default (`engine._ctor_default_markers`).

**Consequences.**

- `_MergeSink.dict_at_slot` applies the marker arm before construction, so a class-block override tunes a nested
  recipe instead of deleting it.
- The one refusal fires only where the mapping could never have meant anything (an object confluid cannot reach
  into). Dict-typed slots, absent slots and routing sub-blocks take the assign arm.
- The load path has a small walk of its own for the recurse arm; folding it and `configure()`'s into one application
  engine is open work.
- A documented divergence on an EMPTY slot: a child the constructor builds in its own body for a constructor
  parameter exists only after construction, so `load()` classifies the slot "assign" while `configure()` sees the
  live child and tunes it ([configure.md](configure.md) → "One load/configure divergence to know"). Building the
  mapping as the slot's ANNOTATED class was rejected: that is annotation-driven promotion, and the class shape
  already breaks the no-work-in-constructors rule.

**Held in the code.**

- Dict-at-slot has ONE dispatch, `broadcast.dict_at_slot_kind`, on every path. Never a per-path arm
  (`tests/test_dict_at_slot.py`).
- Both code spellings of a marker slot tune through `engine._tune_slot_marker`. A runtime kwarg is a call argument,
  never a tune; a full marker at the slot replaces the default. Never a third copy (the ENG-1 group in
  `tests/test_dict_at_slot.py`).
- A constructor-DEFAULT marker builds one child per host (`_broadcast_onto_instance` copies it); sharing is `!ref:`.
- Composition tunes a marker: in `merger.deep_merge` an overlay mapping over a `Target` tunes it (a `Reference` base
  is replaced); a marker over a marker of the same target and kind merges kwargs (`merger._same_marker_target`), a
  different target or kind replaces, a selector never tunes. It recurses itself, never through `tune_marker`
  (single-level, and `broadcast` imports `merger`), and COPIES, never mutates: base markers are shared (the
  marker-merge group in `tests/test_merger.py`, incl. `::test_the_merge_does_not_mutate_the_BASE_marker`).

**Example.**

```python
@configurable
class Host:
    def __init__(self):
        self.engine = Engine(power=-1)          # a live child, no marker

load("h: {_target_: Host, engine: {power: 50}}")["h"].engine.power   # 50
```

```yaml
trainer: !class:Trainer          # def __init__(self, optimizer: Partial[Adam] = PartialClass(Adam, lr=1e-3, weight_decay=0.01))
  optimizer: {lr: 0.1}           # -> PartialClass(Adam, {'lr': 0.1, 'weight_decay': 0.01})
```

**What you may change.** The per-kind effects, but only through the ONE classifier and with both paths' pins updated
together (`tests/test_dict_at_slot.py`). What must not come back is a per-path dispatch: two arms on one path and
three on the other is how the silent destruction shipped.

---

## 16. An id()-keyed store pins what it keys on — by construction

**Context.** A store keyed on `id(obj)` serves a wrong answer once the object dies and its address is reused. The
rule "every marker a memo keys on is pinned" was enforced only at the sites of the first incident. Other id()-keyed
stores had no pin, and each was measured serving a recycled address: `configure()`'s visited `Set[int]` skipped 450
of 512 reachable objects under default gc (the walk's flow temporaries died mid-call); a public-`flow()`
instance-memo write handed one object another's dependency; the slot-tune memo write collapsed 12 tuned slots onto 5
shared instances; the slots cache served a freed unhashable callable's slots to the next object at its address; the
pass-7 `flow_memo` handed one node another node's settled child once it was fed short-lived `tune_marker` copies.

**Decision.** EVERY id()-keyed store pins the object it keys on, and where possible the pin is structural instead of
a discipline:

- `configure()`'s visited store is a `Dict[int, Any]` whose value is the object: recording an id IS pinning;
- `introspect._slots_cache` stores `(target, slots)`: the entry pins its own key;
- every engine memo write (pass-7 `flow_memo` included) appends to `_EngineState.memo_keepalive`.

The pin belongs at the STORE's write, not at the producer of whatever is keyed: a new producer of temporaries must
not be able to re-open the bug.

**Consequences.** Pinned objects live until their pass or call ends: bounded by pass size, and correctness needs
exactly that lifetime. The ordering stamp `_order_resolved` goes on markers only: a tune sometimes returns the BUILT
instance, and stamping that raised `AttributeError` on a `__slots__` target.

**Held in the code.** `tests/test_memo_pinning.py` (each pin's test was proven red against the unpinned code), and
`tests/test_ref_identity.py::test_sibling_list_items_do_not_share_an_instance_via_recycled_ids`.

**Example.**

```python
# configurator.py: the structural form of the rule
visited: Dict[int, Any] = {}
visited[id(obj)] = obj        # the value IS the pin; a Set[int] was the bug
```

**What you may change.** A new id()-keyed store may choose either form (a value that is the pin, or a keepalive
append), but it ships WITH its pin and a test in `tests/test_memo_pinning.py`. Never "optimize" a pin away because
the object "should" be alive: every bug above was that assumption.

---

## 17. Includes and scopes settle by alternating, not by one ordering

**Context.** `include:` splicing and scope resolution are separate passes, and each produces input for the other.
Splicing FIRST leaves a scope block's own `include:` unspliced when the block activates: the directive leaked into
the loaded config as literal data. Splicing SECOND opens the file of an INACTIVE block: a framework-specific overlay
becomes mandatory in every checkout, and a config that loads on one machine raises `ConfigFileNotFoundError` on a
colleague's. Neither single ordering is correct.

**Decision.**

- **Alternate until settled.** `loader._settle_scopes_and_includes` runs `resolve_scopes` then
  `_process_includes_recursive`, repeating while a pass splices anything, and raises after `_MAX_SETTLE_PASSES`
  (10). It must repeat, not run twice: an activated block can splice a file whose own scope block exposes a further
  include. The cap exists because two files including each other from inside scope blocks expose one another's
  directive forever, and the per-splice `_included` set is copied per branch, so it cannot see across passes.
- **A marker's include is not deferred.** A marker is unconditional, always part of the document, so there is no
  file to avoid opening; it splices in the normal pass.
- **The splice is the include paste.** `scopes._splice_key` applies `merger.deep_merge` per colliding key (a fresh
  key copies nothing): a mapping over a marker tunes it, a nested block merges, a restated key re-anchors at the
  later writer. A plain `out[k] = v` deleted the marker, lost the nested block's other keys and kept the earlier
  writer's position, so an activation flipped which later line won. Two `include:` values combine into a list so
  both files are read, and `deep_merge` merges two same-condition `ScopeBlock`s under one key.
- **A deferred include remembers its file.** While a block's file is read, `loader._anchor_deferred_include`
  rewrites each entry the search tiers FIND to the path found. Without it the settle resolved the entry against the
  entry file, and through the two-step door (`load(x, until="raw")` → `load(raw, scopes=…)`) against the caller's
  working directory, silently reading a same-named file there. It probes, never opens, so an inactive overlay still
  need not exist; a total miss keeps the entry as written, so the not-found message is unchanged. Rejected: carrying
  the origin on the block through `resolve_scopes` (the splice drops it), and a path-carrying `str` subclass (the
  dumper cannot represent it).

**Consequences.** Every load pays one extra document walk, the settling pass that finds nothing: measured at 0.11 ms
against a 9–23 ms load of a 27 KB config. A conditional include is truly conditional: the file is not read, not
merely discarded. An include cycle across scope blocks reports a sentence naming the entry file instead of hanging.

**Held in the code.**

- `include:` works in every position; a scope block's include is deferred until the block activates and never opened
  otherwise (the P15 and PA1 groups in `tests/test_includes.py`).
- The splice goes through `merger.deep_merge` per key, never `out[k] = v` (the splice group in `tests/test_scopes.py`).

**Example.**

```yaml
lr: 0.1

torch_only:
  _scope_: { framework: torch }
  include: torch_overrides.yaml   # spliced when activated; NOT OPENED otherwise
```

```python
load("main.yaml")                                  # {'lr': 0.1}; the file need not exist
load("main.yaml", scopes=["framework=torch"])      # torch_overrides.yaml spliced at the block's slot

raw = load("configs/train.yaml", until="raw")      # torch_settings: !scope:framework=torch {include: torch.yaml}
load(raw, until="document", scopes=["framework=torch"])   # reads configs/torch.yaml, never ./torch.yaml
```

**What you may change.** The cap, and which node kinds defer their include. What must not come back is a single
fixed ordering: whichever one you pick is wrong for the other half of the problem. A preprocessor that resolves
interpolation into include paths joins this alternation; it does not precede it. An include path that depends on a
config key is circular: only values from outside the document (environment, CLI, scope activation) can resolve
before the document exists.

---

## 18. Clone is removed — independence is a second marker

**Context.** `Clone` (`_clone_:` / `${clone:}` / `!clone:`) was the deep-copy reference: it resolved like a
`Reference` but yielded an independent instance, with overrides applied by the referent's kind. Two censuses found
zero users. Separately, three spellings put kwargs on a `Reference` (`{_ref_: proto, k: 5}`, `!ref:proto` with a
body, `a.optimizer.lr: 9.0` through a reference) and nothing read them: all three vanished with an empty report.

**Decision.**

- **There is no copy marker.** Independence has one spelling, write the marker again (in plain YAML: `<<:` an
  anchored base); sharing has one, `_ref_` / `${ref:}` / `!ref:`. A ruling on unchanged facts, so §10's
  "escape hatch" tier does not list Clone.
- **The removal is loud.** `_clone_` stays in `keys.RESERVED_KEYS` so the loader refuses it with a location instead
  of loading it as data; `clone` stays in `resolver._MARKER_RESOLVERS` so `${clone:x}` raises instead of surviving
  as a string. They are not dead entries.
- **Kwargs on a reference tune the shared referent** (user ruling, "option A" over refusing). A reference is ONE
  object, no copy, so the kwargs have one consistent meaning: they tune the referent, for every alias.
  `resolver.fold_reference_kwargs` runs once in `loader._load`, after expansion and before interpolation (§21), and
  moves the kwargs into the referent marker's OWN kwargs, exactly what `proto.k: 5` does. They compete at the
  referent's position under the one precedence rule (a later bare key still wins), not as a late tune that beats
  everything. A reference to a plain value cannot carry kwargs and is refused with its location.

**Consequences.** One marker kind fewer for every walker, the dumper, the classifier and `hydraide` to model. A
`!clone:` user gets a located error naming the replacement.

**Held in the code.** The Clone-removal group in `tests/test_plain_format.py`; the reference-kwargs group in
`tests/test_ref_identity.py`. Never tune a reference's kwargs at pass 7.

**Example.**

```yaml
proto: !class:Box {size: 3}
a: !ref:proto                    # SHARED: a is proto
  color: red                     # == proto.color: red, for proto, a and every other alias
c: !class:Box {size: 3}          # INDEPENDENT: a second marker, a second instance
d: {_clone_: proto}              # -> ConfigurationError, located, naming both spellings above
```

**What you may change.** The wording of the refusal. Not the loudness: a removed spelling that degrades to data is
the failure the reserved-key format exists to end (§11).

---

## 19. hydraide — one preprocessor emits a resolved plain document; the runtime consumes it

**Context.** A `load()` applies the ONE precedence rule to a document, and `configure()` re-derived the same rule
over live objects. Two implementations of one rule produced a whole family of defects, each a site where the copies
disagreed (§15 is one). Nothing wrote the resolved document down, so every ordering question was answered by
measuring engine behaviour. The format had also converged on Hydra's vocabulary (`_target_` / `_partial_`) without
being consumable by anything Hydra-shaped, and two zero-user features (Clone, attribute references) each carried a
runtime branch for a spelling a preprocessor makes unnecessary.

**Decision.**

- **`hydraide` is passes 1–7 plus a serializer.** `confluid.hydraide.emit(source, scopes=…)` is
  `dump(load(source, until="settled"), anchor_names=…)`; `check(path)` is "the file is its own resolution" (a
  unified diff otherwise). It emits ONE plain-YAML document: every marker carries its FINAL kwargs, shared markers
  are named YAML anchors (`&preprocess`), deferral is `_partial_: true`, and no `_ref_` survives (a reference to a
  marker is the anchor, a reference to a plain value is inlined, a miss is a located error). Usage and the command
  line (`hydraide emit | check | completion`, the `confluid[cli]` extra): [hydraide.md](hydraide.md).
- **The runtime consumes that document.** Pass 7 (`engine._flow_recursive`, the pass `emit` serializes) settles;
  pass 8 (`engine.instantiate`) builds every `Target` at any depth from its settled kwargs. Anchors share one
  instance through the id-memo; `_partial_` defers.
- **`configure()` is dump → resolve → apply:** `dumper.to_markers(objects)` → merge the config after it →
  `load(until="settled")` → `_apply` writes the settled values back. The rule exists once; there is no second
  walker. A NAMED object is addressable by a dotted attribute path
  (`configure(trainer=t, config={"trainer.model.lr": 0.7})`); a chain of INSTANCE names past the first level
  (`a.b.c.value`) is not a spelling. Measured cost on a 2,500-marker benchmark: `configure` runs the full pass 7,
  188 ms against 163 ms for the walker it replaced.
- **Attribute references are removed** (`${ref:obj.attr}`, `!ref:obj.method()`; user ruling). They have no
  plain-YAML or Hydra form, and settling one built its referent: measured 3.9 s on a config whose split scans 37
  archives, against about 10 ms without. The FIRST segment of a dotted reference decides what it is: a document key
  walks STRUCTURE only (dict keys, list indices: `!ref:cfg.lr`, `!ref:packs[1].name`); anything else is an import
  path (`!ref:posixpath.join`, what `dump()` emits for a function-valued parameter; kept, because `_target_` on a
  function CALLS it and a third construction mode is forbidden). A walk that leaves structure is refused by
  `resolver.refuse_attribute_reference` with the node's `file:line:col` and the rewrite. The rewrite needs no engine
  support: each view is a marker of its own with a selector parameter (`split=`), the recipe anchored and
  `<<:`-merged, every view `!ref:`-ing the same source.
- **Tags are the authoring form, plain the machine form;** both are first-class input and neither warns (§11).
  hydraide's output is byte-identical whichever spelling produced the document. `!partial:` is the tag of a deferred
  marker, `!lazy:` an alias. `confluid.spelling.to_tags` / `convert_file` is the plain → tag codemod for a file a
  human wants to edit again: it writes only when `emit(before) == emit(after)` under every scope activation the
  document declares, and reports what it cannot convert, never guesses.
- **Clone is gone** (§18): a second marker is the one independence spelling, which is what the emitted document
  contains.
- **A position is kept per KEY.** A block tuning a marker stamps every kwarg it writes, at every depth, with the
  top-level keys written before it (`broadcast._stamp_block_positions`): the stamp a top-level dotted line carries,
  read by the same `_dotted_protected` gate and re-emitted by `dump()` the same way. A per-slot verdict was one
  level deep: in `Trainer: {sched: {opt: {lr: 0.5}}}` the grandchild lost to an earlier bare `lr`. Likewise a
  `configure()` key naming an object is written as dotted lines at its own line
  (`configurator._overlay_as_dotted_lines`); folded into the object's marker it sat at the front of the merged
  document and every bare key beat it.

**Consequences.**

- "What did my config resolve to?" is `emit(cfg)`: a file, not an experiment. `load(emit(x)) == load(x)` is the
  contract. The emitted document is CLOSED (no reference in it) and OmegaConf-parseable (`omegaconf` is a test-only
  dependency; parseability, not instantiation, is the contract).
- Construction does not re-run the cascade into a marker's own kwargs (`_flow_target` feeds the resolver the
  marker's own glob blocks only).
- **Two things stay in the engine, for a measured reason.** A marker created INSIDE a constructor (a body slot
  `self.optimizer = PartialClass(Adam)`, a constructor default) is invisible to pass 7: the AST scan knows the
  slot's NAME, not the marker it will hold. Consuming projects rely on a top-level `lr: 0.3` reaching it, so
  `_broadcast_onto_instance` and the post-init dict-at-slot tune (§15) stay, fed from the document's top-level keys.
  It is the one delivery the emitted document cannot show, and `load(emit(x))` still reproduces it because those
  keys are in the document. And the flat-view scanner (`broadcast.py`, §8) IS pass 7.
- A reference is scoped nearest-enclosing-scope-then-root, not root-only: an included FRAGMENT's internal `!ref:`
  must find the fragment's key. A scope never answers with the reference itself.
- Dump-fidelity limits are `configure()` limits: an opaque subtree cannot be re-resolved.
- An anchor does NOT follow an include-overlay tune: the tune COPIES the marker at the key and every alias site
  keeps the original, so `&m` / `*m` is not an authoring replacement for `${ref:m}` under includes.
- Pass 7 threads the slot KEY (`_flow_recursive(slot_key=)` → `_prepare_kwargs(self_key=)` → `_scan_view`), which
  gives a marker nested in a list kwarg, a same-named child and an instance-name block equal to the marker's
  attribute key their slot. For a block-delivered slot that holds no marker, `_view_for(slot)` pops the beaten bare
  keys for the descent.

**Held in the code.**

- `hydraide` adds no pass and re-derives no rule: a wrong emitted document is a defect in pass 7 or `dump()`, never
  in `hydraide.py`. It re-emits `import:` (`loader._IMPORT_ACCUMULATOR`) and refuses exactly what `load()` refuses.
  `load(emit(x)) == load(x)`, `emit(emit(x)) == emit(x)`; identity is per marker, not per container
  (`tests/test_hydraide.py`).
- Click is imported by `confluid.cli` only (a guarded `ImportError` naming the extra). Exit contract: a located
  `ConfluidError` → one stderr line, exit 1; a usage error → exit 2; a stale `check` → exit 1 with the diff on
  stdout; any other exception → one `internal error while resolving …` line, exit 1. A relative CONFIG resolves
  through the search tiers first. `--scope` completion reads
  `discover_dimension_values(load(config, until="raw"))`, falling back to `COMP_WORDS` when Click aborts before
  binding CONFIG; never derive the config elsewhere (`tests/test_cli.py`).
- **Pass 7 settles, pass 8 builds.** The context's bare keys are read at construction only for markers born inside
  a constructor. Never add a third reader of the context at construction (`tests/test_instantiate.py`).
- **A reference is settled once, in pass 7** (`engine._settle_reference`): nearest enclosing scope, then the root;
  never itself; a marker is shared, a plain value inlined; a miss is a located `ReferenceResolutionError` at
  `"settled"` and `"objects"` alike. CLI overrides go `load(until="document")` → merge → `load(document)`
  (`tests/test_list_index_refs.py::test_e2e_drone_labels_index_pattern`).
- **Attribute references:** the refusal sits in `engine._settle_reference` and `engine._flow_reference`; the
  `${a.b}` placeholder refuses entering a marker the same way (`resolver._path_enters_marker`). Nothing is
  constructed for a `Reference`; do not extend the walker into a marker's kwargs. A purely structural resolution is
  inlined by pass 7, and a document key literally named `a.b` wins over the walk
  (`tests/test_attribute_refs_removed.py`, `tests/test_list_index_refs.py`).
- **`configure()`:** a class attribute is not walked into, a marker attribute is tuned in place, the
  constructor-kwargs capture is only a dump fallback (a settled kwarg equal to the capture is skipped when the
  attribute does not exist). It finalizes AFTER applying, post-order. `dumpable_kwargs` and `_apply` read a slot the
  same way: a property-shadowed slot never runs its getter and the captured kwarg is its value; every other slot is
  read with `getattr`, so an `nn.Module` submodule or a `__slots__` slot is configured in place
  (`tests/test_configure_via_document.py`, the C3/C4 group in `tests/test_configurator.py`,
  `::test_configure_applies_values_before_solidify_fires`,
  `::test_configure_does_not_rebuild_an_already_solidified_object`).
- A named overlay the dotted grammar cannot carry (a marker leaf, a glob key) keeps the in-place fold. It is
  recorded by `configurator._record_named_overlay`, one applied record per accepted key; never record in `_set`.
  `_apply` runs `_warn_undeclared` before every set. `scopes=` threads into the inner load.
- **A marker at a slot holding a live child of the SAME class tunes the child** (user ruling); a different class is
  built. Do not generalize to subclasses or containers without a measured case
  (`tests/test_configure_live_child.py`).

**Example.**

```yaml
# base.yaml (either spelling; the tag one shown)         # experiment.yaml
model: &m !class:Model(hidden=32)                        include: base.yaml
lr: 0.1                                                  model.hidden: 64
train_set: !class:Stream                                 torch_only:
  ops: !ref:preprocess                                     _scope_: {framework: torch}
preprocess: [!class:Resize(size=224), !class:ToTensor]     lr: 0.3
optimizer: !partial:Adam
```
```python
from confluid.hydraide import emit
print(emit("experiment.yaml", scopes=["framework=torch"]))   # `hydraide emit experiment.yaml --scope framework=torch`
```
```yaml
model: &model {_target_: Model, hidden: 64, lr: 0.3}     # every contest settled, visible
train_set:
  _target_: Stream
  ops: &preprocess [{_target_: Resize, size: 224}, {_target_: ToTensor}]
preprocess: *preprocess                                  # one list, built once, shared
optimizer: {_target_: Adam, _partial_: true, lr: 0.3}
```
```python
objects = load("resolved.yaml")            # == load("experiment.yaml", scopes=["framework=torch"])
configure(objects["train_set"], config="lr: 0.5")   # to_markers → merge → load(until="settled") → apply
```

**What you may change.** The serializer's cosmetics (anchor names, key order within a node). Not the invariants:
hydraide's output for the two spellings of one document is byte-identical; a construct hydraide cannot express in
plain YAML is REPORTED, never emitted as data; and the runtime never re-derives precedence. A runtime path that needs
the rule goes through the document.

---

## 20. `load()` is the ONE door — every stop point is a stage, not a name

**Context.** The document pipeline has four places a caller may want to stop ([lifecycle.md](lifecycle.md) → "Where
you can stop"): after the raw read (scope discovery must see the `_scope_` blocks before pass 4 splices them away),
after the Fluid IR (a CLI merges its overrides here, BEFORE pass 7 inlines `${ref:}` values), after pass 7 (a graph
editor's YAML → graph import, `hydraide`), and after construction. Each stop was its own function with its own
signature and its own idea of which input shapes it took: one was path-only, one built a list root while another
handed it back unbuilt. A caller had to know five names to reach four states, and two consumers were measured
holding the wrong one.

**Decision.**

- `load(data, *, until: Stage = "objects", context, scopes, solidify, return_paths, texts)` is the one door
  (`texts`: §25). `Stage = Literal["raw", "document", "settled", "objects"]` names the STATE handed back;
  `_STAGES = get_args(Stage)` is the one runtime tuple, and an unknown value raises `ConfigurationError` instead of
  defaulting to objects.
- `load` accepts a path, YAML text or already-parsed data of any shape and runs the passes the input still needs.
  Passes already applied are idempotent, so `load(load(x, until="document")) == load(x)`.
- `return_paths=True` returns `(result, paths)`: every file read for that call, in order, deduplicated, a
  scope-spliced include included.
- Inside the engine, `materialize` (passes 7–9) and `settle` (pass 7) are the PREPARED-data functions `load` calls:
  importable from `confluid.engine`, not exported. The engine imports nothing from the loader.
- Passes 5–6 (dotted-key expansion, interpolation: §21) run ONCE, in `loader._load`, for the data and for an
  explicit `context`; the engine entries run neither. A pass has one home.

**Consequences.**

- One name, one signature, one row in the API index. Every stage takes every input shape: scope discovery needs no
  file (`load("include: base.yaml", until="raw")`), and a list root builds.
- Interpolation is a document pass, so runtime kwargs handed to `flow()` from code keep their text, for a bare type
  exactly as for a code-built marker.
- The input shape decides one thing: a `Path`, or a one-line `str` ending in `.yaml` / `.yml`, NAMES A FILE, and a
  missing one raises `ConfigFileNotFoundError` (a typo'd path must not parse as YAML text and load as nothing). Any
  other `str` is probed on the search tiers, else parsed as text, so `load("hello")` is text
  (`loader._names_a_file`).
- Parsed-data input is COPIED on entry (`merger.document_copy`; markers through a memo, an explicit `context`
  through the same memo).
- Cost: a `load()` on already-loaded data re-runs passes 4–6 (idempotent, microseconds on a real document).

**Held in the code.** `tests/test_load_stages.py`, incl.
`::test_the_engine_entries_run_neither_pass_5_nor_pass_6` and
`::test_runtime_kwargs_of_a_bare_type_are_code_not_document`.

**Example.**

```python
from confluid import load, discover_dimensions

raw = load("experiment.yaml", until="raw")               # passes 1–3: scope blocks intact
dims = discover_dimensions(raw)                          # what a CLI binds as --flags
document = load(raw, until="document", scopes=["framework=torch"])   # 1–6: merge overrides here
document["lr"] = 0.3
settled = load(document, until="settled")                # 1–7: markers with final kwargs, nothing built
objects = load(document)                                 # 1–9: live objects
objects, paths = load("experiment.yaml", return_paths=True)          # + every file read
```

**What you may change.** The stage NAMES (a Literal, one place). Not the shape: do not add a second entry function
for a stage, and do not make a stage reachable for one input shape only.

---

## 21. Expansion runs before interpolation

**Context.** With interpolation ahead of dotted-key expansion, `${train.lr}` answered with whichever literal
`train.lr:` key existed at that moment, while the returned tree answered with the expanded merge (document order,
last wins). One document, two answers:

```yaml
train.lr: 0.2
train:
  lr: 0.1
x: ${train.lr}     # read 0.2 while the tree says 0.1
```

**Decision.** Expansion is pass 5, interpolation pass 6: `loader._load` runs hoist → expand → fold → interpolate.
Two mechanisms keep the reference spellings whole across that order:

- whole-string `${ref:...}` strings become `Reference` markers BEFORE expansion
  (`resolver.hoist_marker_placeholders`): purely syntactic, the stage the `!ref:` tag already occupies;
- `resolver.fold_reference_kwargs` (§18) runs ONCE, after expansion: the dotted route through a reference has landed
  by then, and interpolation's aliasing of a bare reference runs with the kwargs already folded.

**Consequences.**

- `${a.b}` and the returned document give one answer.
- A dotted write through any OTHER unresolved `${...}` string is refused by `merger.expand_dotted_mapping`. The
  alternative was silently replacing the placeholder with a fresh dict. Value substitution is not sharing, and the
  refusal names `${ref:...}` as the sharing spelling.
- A dotted write's VALUE interpolates where it LANDS: `train.lr: ${x.y}` resolves inside `train:`, so a competing
  `train.x.y` wins there, the answer a literal `lr: ${x.y}` written inside the block gets.

**Example.**

```yaml
proto: !class:Sink {v: 1}
use: ${ref:proto}     # hoisted to a Reference before expansion…
use.k: 5              # …so this folds into proto's own kwargs: {v: 1, k: 5}
```

**What you may change.** Not the order: the two-answers defect returns at once. Not the hoist into a lookup: it must
stay syntactic, since resolution before scope-settled data would bind against a tree that still has inactive blocks.
The dotted-write refusal may gain located positions when mapping keys carry them; it must not become a silent
clobber.

---

## 22. The cascade knob has three settings — the middle one closes a `**kwargs` list to what the scan already reads

**Context.** A `**kwargs` constructor makes the accept-list `None`, accept-EVERYTHING, so every bare document key
cascades onto every instance of the class. With only `True` (the permissive default) and `False` (no cascade key
ever lands), neither fits the commonest third-party shape: a library metric family whose base class consumes its
kwargs with `self.x = kwargs.pop("x", default)` and refuses the leftovers. `broadcast=False` cuts off the legitimate
sweeps (`average:` meant for every metric); left open, a training config's `batch_size:` / `max_epochs:` /
`run_name:` landed on every metric instance (measured: three unrelated keys absorbed into one metric's marker per
run).

**Decision.** `broadcast` is the closed three-state `Union[bool, Literal["declared"]]`, on `@configurable` and
`register` alike, converted at the ONE site `decorators._broadcast_flags`. Any other string raises: a misspelled
setting is truthy and would otherwise register a fully OPEN class. `"declared"` stamps a mark that makes
`broadcast._get_acceptable_keys` skip its `**kwargs` early return, so the accept-list is built from
`introspect.slots()` exactly as for a class without `**kwargs`. Nothing is hand-listed and there is no new parser:
the body-slot scan already reads the base's `self.x = kwargs.pop("x", …)` assignments MRO-wide, so the list is "what
the class hierarchy declares".

Rejected: a dataflow analysis of where `**kwargs` flows (following `super().__init__(**kwargs)` chains, subtracting
keywords the child re-binds). confluid is a configuration utility, not a compiler, and the scan's answer is already
correct for the motivating shape, because a consuming base ASSIGNS what it accepts.

**Consequences.**

- Constructor ROUTING is untouched: which keys ride `**kwargs` into the constructor follows the addressing rule
  (`engine._var_keyword_extras` never reads the accept-list). Marker-own kwargs and runtime kwargs behave the same
  with and without the mark, and the base's own "unexpected keyword" refusal still fires for an addressed typo.
- A block-delivered undeclared key takes the normal declared-class route (a located warning, value dropped) instead
  of riding into a constructor crash.
- The settability predicates answer per key (`accepts_any_key` → `False`).
- The closed list is a strict SUBSET of accept-everything: no key that did not land before starts landing.

**Example.**

```python
class MetricBase:
    def __init__(self, **kwargs):
        self.on_cpu = kwargs.pop("on_cpu", False)   # the scan reads this assignment
        if kwargs:
            raise ValueError(f"Unexpected keyword arguments: {sorted(kwargs)}")

class F1(MetricBase):
    def __init__(self, average: str = "macro", **kwargs):
        super().__init__(**kwargs)
        self.average = average

register(F1, broadcast="declared")
# on_cpu: true   (bare)  -> lands (a scanned base body slot)
# batch_size: 32 (bare)  -> does not land (declared nowhere in the hierarchy)
# !class:F1 {average: micro} -> the constructor, as without the mark
```

**What you may change.** The slot kinds the closed list projects follow §12's one enumeration: change them there,
never here. What must not come back: a second parser for "kwargs-reachable names" beside the slot scan, or a
per-class hand-written accept-list argument (the declaration already exists in the class's own source; restating it
is the drift §12 removed). Pin: `tests/test_broadcast_declared.py`.

---

## 23. A value's document spelling is registrable — dump-side only, the load side already exists

**Context.** `dump()` degrades a value it cannot respell to a bare `{_target_: <module.qualname>}` placeholder that
reloads DEFAULT-constructed: a lie about the run the artifact records. Three faithful spellings are built in (a
PathLike as its string, an Enum as its value, a numpy scalar as `.item()`), and the next cases were framework values
no built-in rule should know: a small tensor (a class-weights vector reloading as an EMPTY tensor), a metric
collection (its required constructor argument is not reconstructible from live attributes, so the reload CRASHED).
Measured in a real training run's resolved-config artifact: three placeholder types per run, one unable to reload.

**Decision.** `register_dump_spelling(cls, spell)` is a per-type registry the emission consults. `spell(value)`
returns the value's document form, a `Target` marker or a plain YAML-clean value, or `None` to decline (the
placeholder and its warning stay, e.g. for a tensor above a size cap). The load side is deliberately NOT extensible:
a spelling that emits an ordinary marker is rebuilt by the existing build pass, so round-trip fidelity comes from
machinery that exists, not from a mirrored registry that could drift from it.

Precedence: the built-in spellings win over the registry, and a registered spelling wins over the generic slot-walk
reconstruction, even for a registered instance. A spelling exists precisely where the generic walk gets the type
wrong (a `**kwargs` base whose body slots the constructor chain refuses back, torchmetrics' `beta`). A stamped
instance that surfaces only inside a spelling's marker, past the discovery pre-walk, renders through the object
representer instead of degrading to a placeholder.

**Consequences.**

- The in-memory document (`to_markers()` / `configure()`) keeps live values live: identity is what `configure()`
  maps settled values back onto. Only text emission respells.
- A recipe that lies (kwargs that do not rebuild the value) is invisible at dump time, so a recipe's test MUST be a
  dump → load → equivalence round trip.
- The registry is process-global like the class registry; the test suite restores it around every test.
- Anything without a faithful spelling is a placeholder plus one warning per type (`dumper._represent_opaque`).

**Example.**

```python
def tensor_from_values(values, dtype="float32"):     # the reload target: a plain callable
    return torch.tensor(values, dtype=getattr(torch, dtype))

register_dump_spelling(
    torch.Tensor,
    lambda t: None if t.numel() > CAP else Target(
        tensor_from_values, values=t.tolist(), dtype=str(t.dtype).removeprefix("torch.")),
)
# class_weights: {_target_: torch.Tensor}            # without it: reloads as an EMPTY tensor
# class_weights: {_target_: ...tensor_from_values,   # with it: reloads as the exact vector
#                 values: [1.03, 0.86, ...], dtype: float32}
```

**What you may change.** The set of built-in spellings (they win over the registry and may grow). The consult sites
may not shrink to one: both emission branches reach values the other cannot. What must not come back: a LOAD-side
hook mirroring this registry (the marker IS the load path), or respelling inside `to_markers()` (it would hand
`configure()` a rebuilt value where identity is the contract). Pin: `tests/test_dump_spellings.py`.

---

## 24. A deferred marker remembers its last build — one recipe + one argument set = one object

**Context.** A `PartialClass` was a pure factory: every explicit `flow()` built a fresh object, and build-once was
the caller's job (flow, then write the live object back into the slot). Measured in a real training stack, that
idiom was applied inconsistently: some slots wrote back, others quietly rebuilt their loss or optimizer on every
call. The factory reading also contradicts the intuitive reading of a marker: one recipe, one object, unless
something about the call changes. The user ruled for the intuitive reading, runtime arguments included:
`flow(t, logger=x)` twice builds once.

**Decision.** The marker remembers its LAST build in `engine._PARTIAL_BUILD_CACHE`, a `WeakKeyDictionary` keyed by
the marker itself, as a `(fingerprint, object)` pair.

- The fingerprint is the full call shape: recipe kwargs, positional runtime args, runtime kwargs, the ambient
  solidify-suppression flag. Scalars compare by value, everything else by identity: `==` on an arbitrary object is
  not safe (a tensor answers with a tensor).
- A marker-valued recipe entry is fingerprinted recursively: `configure()` tunes nested recipes in place, and a tune
  must always invalidate.
- One entry per marker, replaced on any change. A keyed table would grow without bound and need hashing of arbitrary
  objects.
- `random=True` classes are exempt (their contract is re-execution). An EAGER `Target` keeps its per-pass
  memoization: the cache is the DEFERRED marker's contract.

**Consequences.**

- Weak keying makes two properties structural: a marker COPY is a new key, so copies never share a build (the
  per-host constructor-default copy, the document copy and `to_markers` need no exclusion code), and the entry dies
  with its marker.
- The snapshot's strong references to the compared values satisfy §16 by construction: identity is compared between
  live objects, never raw addresses.
- A caller wanting a cache hit passes the same objects. `params=model.parameters()` yields a fresh generator per
  call and therefore always rebuilds.
- The write-back idiom is unnecessary and harmless. Sharing across DIFFERENT markers keeps its one spelling, `!ref:`.
- The store is not a `register_pass_cache` member: clearing it per pass would defeat the contract.

**Example.**

```python
t = PartialClass(Trainer, max_epochs=3)
d = flow(t, logger=x)
e = flow(t, logger=x)        # e is d: built ONCE
f = flow(t, logger=y)        # different argument -> fresh build, replaces the entry
t.kwargs["max_epochs"] = 5   # a tune
h = flow(t, logger=y)        # recipe changed -> fresh build
```

**What you may change.** The scalar set (`engine._CACHE_SCALARS`) may grow, by a frozen dataclass of scalars say:
by-value comparison is safe exactly where equality is total and returns a bool. What must not come back: equality
comparison of arbitrary objects in the fingerprint, a multi-entry table, a cache that survives its marker, or a
reading of this as a second sharing mechanism. Pins: `tests/test_partial_cache.py`; usage in
[targets.md](targets.md).

---

## 25. A caller can hand `load` the texts of the files it holds — nothing is staged on disk

**Context.** A program that edits configuration, an editor holding a document split across several files, keeps
every edit in memory until the user saves. `include:` read its target from disk only, so a file that exists only in
the editor could not be loaded. The one way around it was to STAGE: write each held text into the folder for the
length of the load, then put the disk back. Measured with a script that loads one entry file on disk plus one held
include (the document lists its own folder from a `solidify()`, that is, DURING the load):

```text
folder during a staged load:      ['demo.yaml', 'prep.steps.yaml']
folder during load(texts=...):    ['demo.yaml']
staged load, read-only folder:    PermissionError: Permission denied
load(texts=...), read-only folder: ok
disk after two overlapping staged loads: steps: A-unsaved
```

Three failures inherent to staging: every load shows the unsaved file to every other reader of the folder (a file
watcher, a version-control status, a second process); a folder the caller may read but not write cannot be loaded;
two overlapping loads of one file corrupt the disk (the second snapshots the first one's staged text as the
"original" and restores it last). A process-wide lock over every load, save and read fixes only the third.

**Decision.** `load(..., texts=None)`, keyword-only on every overload, maps a file's path to the text to use for it.

- Keys are resolved once (`Path(key).expanduser().resolve()`), so a relative or `~` key names the same file as the
  absolute path.
- The resolved map rides the `_HELD_TEXTS` ContextVar, set for the call, and has ONE reader, `loader._held_text`.
  It is consulted where a config file is probed or read: `loader._exists`, the probe `resolve_config_path` runs for
  every search-tier candidate (and the two probes built on the resolver: a scope block's deferred-include anchoring,
  §17, and the suffix-less "does this string name a file?" test), so a held file exists AT ITS OWN TIER;
  `loader._load_config_file`, which parses the held text through a stream carrying the real path as its name
  (`_HeldStream`), exactly what `open(path)` hands PyYAML, so every `file:line:col` and YAML error mark names the
  real file; and the notes reader (§35).
- Two shapes are refused because they could only be guessed at: a text that is not a `str`, and two keys naming one
  file with different texts.
- This is an I/O option, not a YAML spelling, a precedence rule or a tag, so it sits inside the "configuration
  utility, not a compiler" ruling.

**Consequences.**

- A caller holding files needs no lock and no write permission, and the folder never shows an unsaved file.
- A held file wins over the same file on disk and never jumps a tier: a held `./common.yaml` still loses to
  `graph/common.yaml` on disk for an include written in `graph/`.
- A load run INSIDE the call (a `solidify()` that loads a file) sees the same texts, because a ContextVar is
  inherited by the call's own code; another thread's call sees its own.
- Circular-include detection, `return_paths` and the not-found message for a file that is not held are untouched.
- The parameter is a union of three `Mapping`s because a `Mapping`'s key type is invariant:
  `Mapping[Union[str, Path], str]` alone refused a caller's `Dict[Path, str]` (mypy `arg-type`).
- With `texts=None` the only added work is a ContextVar read for a candidate that does not exist on disk.
- **The one identity is the resolved path AS SPELLED.** `Path.resolve()` follows symlinks but keeps letter case, so
  on a filesystem that ignores case a key spelled `Prep.steps.yaml` does not match `include: prep.steps.yaml`.
  Measured on macOS: with that file on disk the include read the disk text and the held one went unused; with none
  on disk the include was not found. It is a documented limit ([interpolation.md](interpolation.md) → "Spelling"),
  not a second identity: matching by what the disk calls the same file (inode, case folding) needs the file to
  exist, which a held file need not.

**Held in the code.**

- A NEW site that reads a config file reads through `loader._held_text`. Never stage a held text on disk
  (`tests/test_held_texts.py`).
- One search resolver: every relative config path (the entry and each `include:`) goes through
  `loader.resolve_config_path`; existence is `loader._exists`, never a bare `.exists()`
  (`tests/test_search_paths.py`; the tiers are in [search-paths.md](search-paths.md)).

**Example.**

```python
from pathlib import Path

from confluid import load

graph = Path("graph")                                  # on disk: graph/flow.yaml = "include: prep.steps.yaml"
texts = {graph / "prep.steps.yaml": "steps: 2\n"}      # held, never saved
doc = load(graph / "flow.yaml", until="document", texts=texts)   # {'steps': 2}; nothing written
load(graph / "flow.yaml", until="document")            # ConfigFileNotFoundError: not on disk
```

**What you may change.** Which sites consult the held texts: a site that reads a config file without `_held_text`
silently reads the disk behind the caller's back. What must not come back: writing a held text to disk so a load can
see it, a second identity for a file (keys are resolved paths, full stop), or held texts outliving the call that
received them.

---

## 26. An annotation reaches a reader as a type or `Any` — never as text

**Context.** Every slot reader asks a question OF an annotation: is this slot deferred (`Partial[T]`)? mandatory?
does it take a list or a mapping? Two spellings put a *string* where a type belongs:

- a **quoted** annotation (`thing: "Thing"`, or a body slot `self.x: "Optional[str]"`): its AST node is a string
  constant, so evaluating it returns the text;
- **PEP 563** (`from __future__ import annotations`) turns every annotation of a module into a string, and
  `typing.get_type_hints` is all-or-nothing: one name imported only under `TYPE_CHECKING` makes it raise, and every
  parameter of the class falls back to its raw string.

A string answers *no* to every question a reader asks, and nothing raises. One unrelated unresolvable name cost a
whole class its deferral marks and its container routing: a deferred optimizer slot was built eagerly, an addressed
list was refused.

**Decision.**

- `introspect.resolve_string_annotation` is the one resolver for both spellings: each annotation resolves in the
  defining function's globals or degrades to `Any`. It never comes back as a `str`.
- A forward reference nested in a subscript (`Partial["Optim"]`, never a plain string) is evaluated in the same
  scope before degrading (`introspect._evaluate_forwardrefs`, through `get_type_hints` on a probe function, extras
  kept).
- `marked_param_names` projects from `slots()` (filtered to `source == "signature"`) and reads no hints itself:
  §12's one enumeration.
- `resolve_ast_annotation` unwraps (`inspect.unwrap`) before reading `__globals__`: the validation wrapper's globals
  are confluid's own, and reading them typed every body slot `Any`.

**Consequences.**

- An unresolvable name costs only its own slot: that slot becomes `Any` (no deferral mark, no container routing),
  and every other slot of the class keeps its type.
- `slots()` is best-effort by design; `to_pydantic` keeps its own contract and raises `IntrospectionError` (its probe
  still calls `get_type_hints`). For the example below: `IntrospectionError: Cannot introspect Trainer.__init__:
  name 'Thing' is not defined`, so the class constructs with validation OFF and says so once at WARNING
  ([validation.md](validation.md)).
- A body slot spelled like a constructor parameter gets the same answer, deferral included.

**Example.**

```python
from __future__ import annotations                 # every annotation below is a string

from typing import TYPE_CHECKING, List, Optional
from confluid import Partial, configurable

if TYPE_CHECKING:
    from heavy_dependency import Thing             # importable only for the type checker

class Optim: ...

@configurable
class Trainer:
    def __init__(self, optimizer: Partial[Optim] = None, thing: Optional[Thing] = None,
                 layers: List[int] = None) -> None: ...

partial_param_names(Trainer)                       # {'optimizer'}
{s.name: s.annotation for s in slots(Trainer)}
# optimizer -> Annotated[Union[Optim, Fluid], '__confluid_partial__']
# thing     -> Any            (unresolvable: degraded, alone)
# layers    -> List[int]
```

**What you may change.** The scope an annotation resolves in (adding a namespace, say), as long as both spellings
keep going through the one resolver. What must not come back: a reader that calls `get_type_hints` privately, or any
path on which an annotation reaches a reader as a `str`. Pins: the string-annotation group in
`tests/test_introspect.py` (fixtures in `tests/pep563_helpers.py`), incl.
`::test_one_unresolvable_hint_does_not_punish_the_whole_signature` and
`::test_a_quoted_forward_ref_INSIDE_a_subscript_keeps_the_deferral`;
`tests/test_pydantic_export.py::test_an_unresolvable_annotation_still_raises_introspection_error`.

---

## 27. A key shape that would load as silent data is refused at parse time, at one site

**Context.** The reserved-key format exists to end silent degradation (§11): a malformed marker raises instead of
loading as something plausible. Several key SHAPES still loaded as data with no error:

- **A duplicate key.** PyYAML keeps the last value. Two `include:` lines lost a whole file, and the surviving key
  sat at the FIRST occurrence's position, which inverted the later-line-wins rule.
- **A reserved key inside a dotted key** (`model._target_: Box`). The conversion to markers runs while the YAML is
  parsed and dotted keys are expanded afterwards, so `_target_` ended up a literal key of a plain dict.
- **`_partial_` beside `_ref_` / `_scope_` / `_notscope_`.** Each of those discriminators returns before the
  `_target_` branch reads the modifier, so it was dropped and the node flowed EAGERLY.
- **A `<<:` merge from a tag-spelled anchor.** A YAML merge copies keys, never a tag, so the merged node loaded as an
  inert dict, while the same merge from a reserved-key anchor became a marker.
- **An empty dotted segment** (`a..b`) minted a `''` key nothing can address.

**Decision.** Each shape is refused with a located `ConfigurationError`, at ONE site, `loader._refuse_malformed_keys`.
Both mapping constructors call it: `map_constructor` for untagged mappings (before the fast path to PyYAML), and
`_str_keyed_mapping`, the one helper the tag constructors share. The two spellings cannot drift apart. The
`_partial_` check sits in `loader._reserved_to_marker`, right after the discriminator is chosen and before the
per-discriminator branches. Two identity rules keep the duplicate check honest: a key is `(tag, value)`, so `1:` and
`"1":` are different keys; and merge keys are skipped, because a merged key the node also writes literally is an
override, not a duplicate.

Rejected: repair. Re-converting a reserved key after dotted expansion would be a second conversion site (§11 allows
exactly one), and a marker built there has no YAML node, so every later error about it would lose its
`file:line:col`.

**Consequences.**

- A document is valid or invalid independently of the run's `--scope`: the refusals are parse-time, so an inactive
  scope block is checked too.
- The false-positive guards are pinned beside each refusal: only the six reserved names are special
  (`model._custom_: 3` and `model.size: 3` load), a dotted kwarg merging into a marker written as a nested block
  still builds, and a scope block without `_partial_` is untouched.
- A dotted write INTO a list (`a.0: 99`) is not a key shape the parser can see; it is refused at expansion, in
  `merger.expand_dotted_mapping`.

**Example.**

```yaml
lr: 0.1
x: 1
lr: 0.5             # duplicate key 'lr' at main.yaml:3:1 (first written at line 1) …
```

(`include:` was refused the same way until record 45, which reads each one where it stands.)

```yaml
model._target_: Box   # 'model._target_' at main.yaml:1:1 puts the reserved key '_target_'
                      #   inside a DOTTED key … write it as a nested block instead
```

```yaml
opt:
  _ref_: proto
  _partial_: true     # _partial_ only modifies _target_, but this mapping carries _ref_ —
                      #   put it on the node _ref_ points at (at main.yaml:2:3)
```

**What you may change.** The wording of each message, and the set of refused shapes: a new key-shape rule is added
inside `_refuse_malformed_keys`. What must not come back: a refusal added to one caller only, a mapping-building
constructor that bypasses `_str_keyed_mapping`, or a repair step that re-converts reserved keys after expansion.
Pins: the duplicate-key group in `tests/test_loader.py`; the P16, P10 and merge-key groups in
`tests/test_plain_format.py`; `tests/test_loader.py::test_an_empty_dotted_segment_is_refused`;
`tests/test_plain_format.py::test_a_merge_from_a_TAG_spelled_anchor_is_refused`;
`tests/test_merger.py::test_a_dotted_write_into_a_list_is_refused`.

---

## 28. A string accepted for a number or a bool reaches the object as that value

**Context.** The constructor wrap validates a call's arguments against `to_pydantic(cls)` and calls the real
`__init__`. Pydantic's lax mode accepts the text of a number for an `int` / `float` field and `"false"` / `"0"` /
`"off"` for a `bool` one, so validation passes on a value that is still text. YAML 1.1 makes the number case common:
`1e-4` and `5220e6` are strings to it (a float needs a dot and a signed exponent). Passed on as given, a document
that looks numeric builds objects holding strings: `Loader(shuffle="false").shuffle` is truthy, `dump()` writes the
text back, and `"5e3" - "1e3"` raises a `TypeError` far from the document.

**Decision.** Validation hands back the conversion it made, for strings that became numbers or bools only, at any
depth of a plain `list`, `tuple` or `dict`.

- `validation._accepted_scalar` is the one leaf predicate: a `str` that validated into an `int`, `float` or `bool`.
- `validation._accepted_value` walks a container beside the value the schema validated it into, replaces those
  leaves (a mapping's keys too), rebuilds the container AS GIVEN (a list given to a `Tuple` field stays a list) and
  returns the original object itself when nothing changed.
- `validate_kwargs` returns the kwargs whose value changed; the `__init__` and function wrappers rebind those
  arguments (positional ones included) before the call and in the captured `__confluid_kwargs__`.
  `validate_setattr` returns the value `configure()` sets.

Rejected:

- Adopting every value pydantic validated: it also turns an `int` into a `float`, a list into a tuple, a `str` into
  a `Path`, changes nobody asked for, across every class.
- Reading `1e-4` as a float in the loader (YAML 1.2's rule): a `str` parameter given `1e3` would be refused, and
  only documents would be fixed, not Python callers.
- A per-class opt-in.
- Pairing a `set`'s elements: it has no order, and `"1"` and `"01"` both validate into `1`.

**Consequences.**

- What validation did not check is untouched: nothing is converted under `"off"`, a value refused under `"warn"`
  passes as given, a container holding a deferred marker is skipped whole (it is validated at flow time), and a
  plain attribute assignment in Python is not confluid's to see.
- A `str` parameter, a `Union[float, str]` or `Union[bool, str]` (pydantic's smart union keeps the exact `str`
  match) and every non-string value keep their identity. So does a container the walk cannot pair: a `set`, a list
  or dict subclass, or one the schema resized.

**Example.**

```python
@configurable
class Optimizer:
    def __init__(self, lr: float = 1e-3, name: str = "sgd", nesterov: bool = False) -> None:
        self.lr, self.name, self.nesterov = lr, name, nesterov

Optimizer(nesterov="false").nesterov             # False, not the truthy text
load("!class:Optimizer {lr: 1e-4, name: 1e3}")   # lr=0.0001; name='1e3' stays text
Optimizer(lr=1).lr                               # 1: an int, as given

@configurable
class Bank:
    def __init__(self, freqs: List[float] = None, span: Tuple[float, float] = (0.0, 1.0)) -> None: ...

load("!class:Bank {freqs: [2400e6, 2480e6], span: [1e6, 5e6]}")
#   freqs=[2400000000.0, 2480000000.0]; span=[1000000.0, 5000000.0], the list it was given, not a tuple
Bank(freqs=[1, "2e0"]).freqs                     # [1, 2.0]: the int stays an int
```

**What you may change.** Which validated types count as the value a string stands for (widen `_accepted_scalar`
only with a measured case), and which containers the walk pairs, with a pairing rule that cannot pick the wrong
element. Not: adopting pydantic's coercions for non-strings, converting where nothing was validated, or changing a
container's type. Pin: `tests/test_accepted_strings.py`.

---

## 29. A class met again while its model is built is a forward reference

**Context.** `to_pydantic` converts each parameter's annotation, and a parameter typed with another `@configurable`
class becomes `Union[TheClass, to_pydantic(TheClass)]`. A field naming its own class (a tree node's
`children: Optional[List["Node"]]`), or two classes holding each other, would start the same build again until the
stack runs out. The `RecursionError` takes `model_json_schema()` of the class and of every class holding it, and
the constructor-validation hook, which catches a mirror that cannot be built, stops validating them.

**Decision.**

- The classes whose model is being built are tracked (`_IN_FLIGHT`). Meeting one again names its model by a
  `ForwardRef` unique to the class instead of building it.
- Every generated model is created in the module `confluid._models` (its `__module__`), and a finished build
  registers its model there under that reference. That is the namespace pydantic's PUBLIC `model_rebuild()`
  resolves a forward reference in.
- A model waits in `_WAITING`, seen only under the build lock, until `model_rebuild()` resolves every reference it
  holds. Only then does it reach the lock-free `_MODEL_CACHE`.
- A failed build or a failed publish drops the waiting models with their names. `to_pydantic.cache_clear` clears
  the cache, the waiting table and the names.

Rejected:

- Returning the in-flight model class itself: it does not exist until `create_model` returns.
- Handing the references to `model_rebuild` through its private `_types_namespace` parameter: pydantic may drop it
  in any 2.x release. Measured with the parameter gone: `TypeError` from `to_pydantic` and `PydanticUserError:
  NodeConfig is not fully defined` from the constructor, for every recursive class.
- Names in `pydantic_export`'s own namespace: a real module's globals should not grow generated names, which is why
  `_models` holds nothing else.
- A depth limit: a schema cut at depth N is a different schema.

**Consequences.**

- A recursive class has a finite schema (`$defs` holding its model once, a `$ref` to itself) and validates a nested
  document at every depth.
- Another thread never receives a model that cannot validate yet.
- When pydantic refuses to resolve the references, the next call builds afresh; meanwhile the constructor degrades
  to validation off with one WARNING. A half-built model is never handed out as finished.
- A generated model reports `__module__ == "confluid._models"`.

**Example.**

```python
@configurable
class Node:
    def __init__(self, value: int = 0, children: Optional[List["Node"]] = None) -> None:
        self.value, self.children = value, children

Model = to_pydantic(Node)                                    # a finite model, no RecursionError
Model(children=[{"value": 2, "children": [{"value": 3}]}])   # validates every level
Node(children=[Node(), "not a node"])                        # ValidationError: the constructor is checked
```

**What you may change.** How the reference is spelled, and the module that holds it. Not: publishing a model before
its references resolve, a second build of a class while its first is in flight, or a private pydantic parameter.
Pins, in `tests/test_pydantic_export.py`: `::test_a_class_that_contains_itself_has_a_finite_model`,
`::test_two_classes_that_refer_to_each_other_share_their_models`, `::test_only_finished_models_are_handed_out`,
`::test_a_failed_build_leaves_nothing_waiting`, `::test_a_reference_resolves_through_pydantic_public_api_only`,
`::test_the_models_live_in_confluid_models_and_name_their_references`,
`::test_a_failed_publish_leaves_nothing_waiting_and_the_constructor_degrades`.

---

## 30. The reserved key names live in a leaf module

**Context.** The loader parses the reserved keys (`_target_`, `_partial_`, `_ref_`, `_scope_`, `_notscope_`, and
the removed `_clone_` it still refuses, §18), and it imports the resolver at the top of the file. The resolver (a
quoted marker's refusal names the plain spelling to write) and the dumper (a dump emits the plain spelling) need the
same names. Taken from `loader`, they would need a function-local import to dodge a cycle that exists only because
of where the strings live.

**Decision.** `confluid.keys` holds the names and `RESERVED_KEYS`, and imports nothing from confluid. The loader,
the resolver and the dumper import from it at the top of the file. The loader keeps what is about PARSING the keys
(`_DISCRIMINATORS`, the marker gate, the refusals).

Rejected:

- Function-local imports of `loader`: each is a line a reader must explain, and the explanation is "to dodge the
  loader".
- The names in `fluid`: the markers do not own their YAML spelling (`spelling` and `hydraide` convert between two
  spellings of the same marker).

**Consequences.**

- `resolver` and `dumper` do not import `loader` at all.
- The names stay reachable as `confluid.loader.TARGET_KEY` because the loader imports them, not because it defines
  them.
- No module but `keys` writes a reserved key as a string literal: `spelling`, `pydantic_export` (the plain-marker
  form) and `fluid` (a scope block's `repr`) spell them by the constant. A token scan of the package pins it.

**Example.**

```python
from confluid.keys import RESERVED_KEYS, TARGET_KEY

RESERVED_KEYS                 # frozenset({'_target_', '_partial_', '_ref_', '_clone_', '_scope_', '_notscope_'})
{TARGET_KEY: "pkg.Model"}     # the plain spelling the dumper writes and the resolver names in a refusal
```

**What you may change.** The set of names, together with the loader's gate that reads it. Not: an import of
anything confluid into `keys`, a function-local import of `loader` in a module below it, or a reserved key written
as a string literal outside `keys`. Pin: `tests/test_layering.py`.

---

## 31. A placeholder's fallback is author text, and may hold placeholders

**Context.** A regex that ends a placeholder's arg at the first `}` cannot read a fallback that names another
variable, the spelling a run directory with a default needs: `${env:RUN_DIR,${env:PROJECT_ROOT}/runs}`. It gives
silent garbage: `${env:PROJECT_ROOT/runs}` with `RUN_DIR` unset, `<RUN_DIR>/runs}` with it set, and no error either
way.

**Decision.** The nested spelling is supported (user request). It is OmegaConf's, not a new grammar.

- A placeholder is found by `resolver._scan_placeholder`: a `${` inside its arg opens a nested placeholder whose `}`
  does not close the outer one; any other brace is text. It is the one scanner for the whole-string match, the
  embedded substitution and the `${ref:}` hoist.
- A fallback is read by `resolver._resolve_fallback`, only on a miss, as author text: nested placeholders and bare
  `$VAR` resolve. A fallback that is one placeholder keeps that value's type; any other is substituted text, parsed
  like a plain fallback.
- When a nested placeholder misses, the outer one misses too and stays as written, never a value half substituted.
- A `${ref:...}` inside a fallback is refused: a fallback is a value, not an object to share.

Rejected:

- Refusing nested fallbacks with a located error: the spelling is common, and unambiguous.
- A conditional "append when set" form (`${RUN_DIR:+...}`): a new spelling, which the ruling "a configuration
  utility, not a compiler" rules out.

**Consequences.** Interpolation stays single-pass (§7): a VALUE substituted into a fallback is never scanned again.

**Example.**

```python
from confluid import load

load("runs: ${env:RUN_DIR,${env:HOME}/runs}/exp")["runs"]          # RUN_DIR unset -> '/Users/me/runs/exp'
load("p: ${env:A,${env:B}}/x")["p"]                                # both unset   -> '${env:A,${env:B}}/x'
```

**What you may change.** Which resolver names take a fallback. Not: a regex that ends an arg at its first `}`, a
fallback read before the placeholder misses, a partly substituted fallback, or a second scanner. Pin:
`tests/test_placeholder_fallbacks.py`.

---

## 32. A graph as a Python script is written from `dumpable_kwargs`

**Context.** A consuming project exports the settings it measured in three forms: a run config, the settings
document, and a Python script a reader can edit and run without confluid's loader. The first two are `dump()`. The
third needs a writer that cannot disagree with them.

**Decision.** `dump_python(obj)` writes constructor calls whose keyword arguments are `dumpable_kwargs` of each
object, the reconstruction `dump()` uses, and consults the registered dump spellings the same way (§23).

- A class is imported by `module.qualname` only when that path imports back to the class itself. Two classes of one
  name are imported under an alias.
- An object met twice is a variable, so the script's graph shares it.
- Everything a script cannot build is a `PythonDumpError` naming the path from the variable: an object with no
  reconstruction, a set, a deferred marker (a script builds objects, and a marker means "build later"), a cycle, a
  class with no importable path.

Rejected:

- Emitting `confluid.load("""<dump>""")`: a script with the settings inside a string is not code a reader edits.
- A placeholder for an opaque value, as `dump()` writes: a script that runs and builds something else is worse than
  a refusal.

**Consequences.** The contract is measurable: `dump(<what the script builds>) == dump(<the original>)`.

**Example.**

```python
from confluid import dump_python

print(dump_python(Mixture(tones=[Tone(frequency_hz=2.4e9)]), name="mixture"))
# from shapes import Mixture, Tone
#
# mixture = Mixture(tones=[Tone(frequency_hz=2400000000.0, level_db=0.0)], duration_s=0.01)
```

**What you may change.** The line width (`python_dump._WIDTH`, 100) and the variable names of shared objects. Not:
arguments from a walk of its own instead of `dumpable_kwargs`, or a value a script cannot build written as anything
but a refusal. Pins: `tests/test_python_dump.py`, `examples/python_script/`.

---

## 33. A config shipped by an installed distribution is named `pkg://<distribution>/<path>`

**Context.** A project's configs that include another project's by relative path
(`../../../other-project/config/a.yaml`) hold only where both checkouts sit side by side. On a machine that installs
the projects from wheels there is no `other-project/` folder. The configs have to travel in the wheels, and an
include has to name a file by what is installed, not by where a checkout lies. User request, which authorized the
new spelling under the "configuration utility, not a compiler" ruling.

**Decision.** `pkg://<distribution>/<path>`: the distribution's name as `pip install` takes it, and the file's path
in that project's folder. `resolve_config_path`, the one path probe, hands it to
`packages.resolve_package_reference` before any search tier. That reads the distribution's own install metadata:

- An editable install's `direct_url.json` (PEP 610) gives the checkout, read in place. A build-left
  `<project>.egg-info` beside a `pyproject.toml` counts as that checkout too: a process started in that folder
  finds it first, and it shadows the install's metadata.
- Any other install is a wheel, and the file is the `RECORD` entry ending in `share/<normalized name>/<path>`
  (wheels ship configs as `data` files there).
- Only the named distribution's files are searched, so two distributions whose names share a prefix (`shared`,
  `shared-5g`) never read each other's.
- A miss is a `ConfigFileNotFoundError` naming the distribution, its version and the file (an include's miss is
  prefixed with the including file). `..` is a `ConfigurationError`.

Rejected:

- A path relative to an import package (`importlib.resources`): several distributions share one import namespace,
  and a project's `config/` and `examples/` lie outside its package folder.
- Searching every installed distribution for the path: a file of one project would be found under another's name.
- `sys.prefix/share/...` without `RECORD`: a user or `--target` install puts data elsewhere.

**Consequences.**

- The same document reads the checkout's file in a workspace of editable installs and the shipped copy elsewhere.
- A distribution's relative includes keep working inside its shipped copy, since the copy keeps the project's
  layout.
- A file the wheel does not list is not found, even if it lies in the folder.
- A held text (`texts=`, §25) is never a `pkg://` file.

**Example.**

```python
from confluid import load, resolve_config_path

resolve_config_path("pkg://shared-configs/config/base.yaml")
# editable:  /home/me/shared-configs/config/base.yaml
# wheel:     /home/me/.venv/share/shared-configs/config/base.yaml
load("pkg://shared-configs/config/base.yaml")
```

**What you may change.** The messages. Not: a second lookup order, a search beyond the named distribution, a `..`
escape. Pin: `tests/test_package_includes.py`.

---

## 34. The instance walk spells every step as a dotted segment, in the path grammar's own form

**Context.** `get_hierarchy_from_instance` walks a live object graph and reports `{path: (type, value, doc)}`. The
paths are not display-only: a consuming CLI prints them as option names, and a consuming experiment tracker logs
them as parameter names. There is ONE path grammar (`resolver._parse_path_segments`), and under it a bracket step is
not a neutral spelling:

- `items.0` and `items[0]` are equivalent: an all-digit bareword is tokenized as an index.
- `kwargs[source]`, a non-numeric name in brackets, is an index REFERENCE: "resolve a variable named `source` in
  the walking context and step by its value". The walk means the literal dict key, which is `kwargs.source`.

A walk that writes brackets for a dict held in a slot emits paths the project's own resolver reads as something
else.

**Decision.** All four container branches of `schema._walk_instance` (list, slot dict, post-construction dict,
top-level dict) spell a step as a dotted segment: `items.0`, `kwargs.source`. The walk writes no bracket. The
reference grammar that READS brackets is untouched (`${items[0]}`, `!ref:packs[idx].name`).

This is "one path grammar, one policy" applied to the walk's output: a path the walk reports is a path the grammar
reads back. It adds no spelling, so it stays inside the "configuration utility, not a compiler" ruling.

The reader's side of that rule: `resolver._parse_path_segments` + `_walk_path_segments` are the one grammar and the
one policy, never a second of either. A miss is `PATH_MISS`, never `None` (a found `null` is a hit); `_lookup_path`
keeps the `None` contract for pass-6 aliasing and `$key`. An int segment steps into a dict by the int key first,
then the digit string.

**Consequences.**

- A consumer sees dotted segments, never `[`. A tracker deriving parameter names from the walk gets names an
  MLflow-backed server accepts as written; with a bracket, one dict in a configuration cost the run its whole
  parameter set.
- A dict key that itself contains a dot is ambiguous in the reported path (`kwargs.a.b` for the key `"a.b"`). The
  walk reports a path for reading and addressing, not a round-trip encoding; a key needing exactness is addressed
  by the reference grammar, where the bracket form carries it.

**Example.**

```python
@configurable
class WithDict:
    def __init__(self, kwargs: Dict[str, SimpleLeaf]) -> None:
        self.kwargs = kwargs

get_hierarchy_from_instance(WithDict(kwargs={"source": SimpleLeaf(x=7)}))
# "WithDict.kwargs.source.SimpleLeaf.x"      never "WithDict.kwargs[source].SimpleLeaf.x"
get_hierarchy_from_instance(WithList(items=[SimpleLeaf(x=1)]))
# "WithList.items.0.SimpleLeaf.x"
```

**What you may change.** The spelling is not a precedence or resolution rule, so it is open: change all four
branches together, and whatever the walk writes must tokenize under `_parse_path_segments`. Not: a bracket for a
dict key, one branch spelled differently from the others, or a second form taught to the resolver to make a new
walk spelling resolvable. Pins, in `tests/test_schema_from_instance.py`:
`::test_every_path_the_walk_produces_resolves_under_the_path_grammar`,
`::test_a_list_item_is_a_numbered_SEGMENT_of_the_path`,
`::test_a_dict_key_is_a_SEGMENT_of_the_path_wherever_the_dict_is_held`.

---

## 35. A config's notes are read from its text, and a class's help from its source

**Context.** A command that runs a config shows its options in a tab-completion listing and in `--help`. The
settings an author puts at the top of the file come out without help: PyYAML drops comments, and the help of the
class parameter each key feeds is only reachable by importing the class. Measured: 2.7 s for one class of a
consuming project, far too slow for a TAB.

**Decision.** `confluid.notes` reads both without building anything.

- `document_notes(path)` composes ONE file with PyYAML (nodes with their lines, nothing constructed) and reads from
  the text: each top-level key's comment, the `(class, parameter)` each `!ref:<key>` feeds, and every scope block
  with its comment.
- A key's comment is the run of comment lines directly above it; a blank line or a section rule ends the run. A
  section rule (`notes._RULE`) is a comment line holding four or more of one rule character (`-`, `=`, `*`, `~`,
  `_`) in a row: it heads the keys below it, it is not the first key's help. Prose dashes (`a -- b`, `---`) are
  fewer than four and stay text. With no comment above, the key takes the comment ending its line, carried on
  through the comment-only lines below it whose `#` stands in the same column (those are never the next key's
  comment).
- `KeyNote.children` holds, for a top-level key whose value is a plain mapping (no class, not a scope), the notes of
  the keys under it, recursively. `!ref:standardize.only` is listed under `standardize` and under
  `standardize.only`. Whether such a block is a group of knobs is the front end's to decide.
- `source_param_docs(target)` finds the module's file with `importlib.util.find_spec` (which imports the packages
  above it, never the module), parses it with `ast`, and reads the class's `Args:` block with the parser
  `parse_param_docs` uses. A package's `from .module import Class` re-export is followed by file.
- `source_params(target)` reads the constructor's parameters the same way (user request: a switch no config wrote
  was missing from a listing): a default is shown only when it is a literal (`ast.literal_eval`), a yes/no
  parameter is known by its `bool` annotation or default.

It reads and reports. It adds no pass, no spelling and no resolution rule: the loader never sees a comment, and a
key's notes change nothing about its value.

**Consequences.**

- Measured on a consuming project's config: its four keys, its scope and the help of the three classes it names, in
  0.13 s.
- Limits: base classes are not followed (an undocumented subclass has no help); a registry name without its module
  (`!class:Builder`) has none; a package whose `__init__` is heavy is imported when it sits ABOVE the class's
  module (the re-export hop reads files and imports nothing).

**Example.**

```yaml
# -- Knobs ------------------------------------------
fft_size: 30kHz    # the spectrogram's bins          -> comment: "the spectrogram's bins"
```

```python
notes = document_notes("run.yaml")   # folders: [] under "# The folders read." … runnable: … source_dirs: !ref:folders
notes.keys[0]   # KeyNote(name='folders', line=2, comment='The folders read.', feeds=(('shapes.Builder', 'source_dirs'),))
source_param_docs("shapes.Builder")["source_dirs"]   # its Args: help; shapes not imported
source_params("shapes.Builder")[1]   # SourceParam(name='count', annotation='int', default='0', switch=False)
```

**What you may change.** Which comment lines belong to a key (a comment block shared by the keys below it) is
presentation and open. Not: a comment that reaches the document or changes a value, or importing a class to answer
its help. Pin: `tests/test_notes.py`.

---

## 36. A dump can show a deferred slot's defaults — `dump(defaults=True)`

**Context.** A built object dumps every slot, so a run's resolved configuration lists each of its settings. A
deferred slot (`_partial_: true`, an optimizer the run builds with `params=model.parameters()`) stays a marker, and
a marker dumps only what it was given: an AdamW slot shows `lr`, `weight_decay`, `betas`, `eps` and none of AdamW's
other six parameters, which the run nevertheless uses.

**Decision.** An opt-in `defaults=True` (user choice: an option of confluid's dump, over a front end reading
confluid's internals itself). The `Target` representer, and the non-`@configurable` built-object branch, which dumps
its captured arguments, append the defaults the body does not state (`dumper._unstated_defaults`):

- each `keyword` slot of the target, read through `slots()` (§12); a string target is resolved by
  `registry.resolve_class`, non-strict;
- only one with a default a document can spell (`dumper._spellable_default`), a tuple as a list;
- after the stated keys, in signature order.

It happens at emission: the marker is never mutated, so a dump of a document a run still holds cannot change that
run.

Rejected:

- Filling the markers before the dump: a shared marker would carry the defaults into the run, where an explicit key
  no longer lets a later broadcast reach it.
- Spelling every default: a sentinel object or a function would dump as a placeholder or a reference, which
  reloads as a different value than the signature's default.
- Defaults on by default: a dump records what was configured, and `hydraide`'s emitted document stays the author's.

**Consequences.**

- A reloaded dump states the defaults as keys. They are the values the signature holds, so the build is the same.
- A target that resolves to nothing adds nothing, silently: the marker is dumped as given.
- A default the document cannot spell is left out, so the dump is complete only up to those.

**Example.**

```python
dump({"optimizer": PartialClass(DemoOptimizer, lr=0.01)}, defaults=True)
# optimizer: {_target_: DemoOptimizer, _partial_: true, lr: 0.01, momentum: 0.9}
```

**What you may change.** Widen `_spellable_default` to a type the dumper spells faithfully (a `Path`, an `Enum`)
with a round-trip test. Not: mutating the marker, adding a default the signature does not hold, or turning the
option on for `hydraide`. Pin: `tests/test_dump_defaults.py`.

---

## 37. Go to definition reads the config's text and the classes' source; the registry only on request

**Context.** A config names its classes (`!class:pkg.mod.Net`, `_target_: …`), the files it includes and the
modules it imports, and a reader wants to jump to each from the editor. The answer must come at the speed of a
click, for an unsaved buffer, and match what `load()` would read. Importing is too slow. Measured in a large
environment: importing every `confluid.configurables` entry point took 73 s and pulled in torch, and
`importlib.util.find_spec` of one module imported the packages above it (1.7 s and 2 300 modules).

**Decision.** `confluid.locate` reads the text and the source files; its `locate` path imports nothing (user
request).

- **The text.** PyYAML composes the buffer (nodes with their marks, nothing constructed). A text it cannot compose
  still gives the marker tags scanned before the error. Columns are UTF-16 code units, the editor's.
- **A dotted target** is looked up in source: the top-level package is asked of every finder on `sys.meta_path` (so
  editable installs are found) and pooled with every `<sys.path entry>/<name>` folder (what `pkgutil.extend_path`
  adds); each further part is a `.py` file or a folder there, never `find_spec` of a submodule. `ast` finds the
  `class` / `def` (else the assignment), following `from .x import Name`, `from .x import *` and a lazy-export table
  (a dict literal naming the module, beside a `__getattr__`) up to four hops (`_REEXPORT_HOPS`).
- **An include** goes through `resolve_config_path` (the one search resolver, never a copy) with the including
  file's folder as `base_dir` and its project (the nearest `pyproject.toml`) as the working folder.
- **A `pkg://` value** links under any key or list: a plain or quoted string scalar that STARTS with `pkg://` (the
  grammar of §33, resolved by `resolve_package_reference`). The whole value must be the reference: `hint: run
  pkg://…` is text, a comment and a mapping key are not read, a tagged value is not a string.
- **A `config:` path**: a string value of the key `config` ending `.yaml` / `.yml` (confluid's own mark of a file
  name, §20) is the config another run reads. That run starts from the project folder and never sees the file
  naming it, so it is `resolve_config_path` with no `base_dir`: a file beside the naming one is NOT found. Both
  this and a `pkg://` value are reported as kind `include`, so the editor protocol does not change.
- **A registry name** is `deferred`: only `resolve_target` imports, the entry points once per process, then
  `resolve_class(strict=True)` (§43 holds how it answers).
- **`kinds=`**: `locate(text, path, kinds=("include",))` looks up the kinds asked for and skips the rest; `None` is
  every kind. A front end that keeps only the includes otherwise pays for every `!class:` of the file. Measured on
  a four-run workflow's listing: 0.1 s of 0.2 s.
- **The editor** talks to a long-lived `python -m confluid.locate --serve` (one JSON request per line): the
  registry's import is paid once per window. The protocol writes on a duplicate of file descriptor 1, and fd 1 is
  pointed at stderr, so a package that prints while it is imported cannot corrupt an answer. The VS Code client is
  `editors/vscode/` ([`editor.md`](editor.md)).

Rejected:

- Linking every string that exists as a file: it probes the disk for every scalar of every document.
- A list of keys wider than `config`: a key name says nothing about its value. One more goes in `_RUN_KEYS` with
  its test.

**Consequences.**

- Measured over every YAML file of one workspace: 1 698 of 1 917 class mentions found from source (14 s for all of
  them, 0.2 s for one file). The other 219 are registry names and classes made at run time, found on click. 80
  `pkg://` values outside `include:` linked, none unresolved.
- A source-reading answer can differ from the import's where a module rebinds a name at run time. The reading
  prefers a `class` or `def` over a later assignment that rewraps it (`Model = register(Model)`).

**Example.**

```python
locate("m: !class:confluid.loader.load\nt: !partial:Trainer\n", "config/run.yaml")
# [Mention(kind='class', text='confluid.loader.load', line=0, start=10, stop=30,
#          target=Location(path='.../confluid/loader.py', line=...), deferred=False),
#  Mention(kind='class', text='Trainer', line=1, start=12, stop=19, target=None, deferred=True)]

locate("steps:\n  - config: pkg://my-dist/config/a.yaml\n  - config: config/b.yaml\n", "p/config/run.yaml")
# [Mention(kind='include', text='pkg://my-dist/config/a.yaml', line=1, start=12, stop=39, target=..., deferred=False),
#  Mention(kind='include', text='config/b.yaml', line=2, start=12, stop=25, target=..., deferred=False)]
# each target is the file when it exists, else None
```

**What you may change.** More import shapes for the source reading (a `TYPE_CHECKING` block, an `import pkg.mod as
Name`), each with a test that it imports nothing; another key whose value names the config another run reads
(`_RUN_KEYS`). Not: importing a module on the `locate` path, or an include lookup with an order of its own. Pins, in
`tests/test_locate.py`: `::test_a_dotted_class_is_found_in_its_source_without_importing_it`,
`::test_the_served_process_keeps_stdout_for_the_protocol`,
`::test_a_package_reference_is_a_link_whatever_key_holds_it`,
`::test_a_package_reference_that_is_not_the_whole_value_is_no_link`,
`::test_a_config_path_is_found_where_the_run_it_starts_reads_it`,
`::test_a_config_value_that_names_no_file_is_no_mention`, `::test_only_the_kinds_asked_for_are_looked_up`.

---

## 38. A dump's key is the dumper's own document, one step before the text

**Context.** A consumer names what it keeps by a hash of an object's dump, and has to know before every use whether
the object is still what it was: a setting may have been changed on the built object. Dumping each time and
comparing the text costs 72 µs for an object of four settings and 273 µs for a list of five (measured); under the
profiler 88% of a dump is PyYAML's serializer and emitter, writing a text that is then only compared.

**Decision.** `dump_key(obj, qualified=False)` returns the represented document as nested tuples (`_node_key`: each
node's tag, value and style; a node reached twice as a back-reference) and never serializes it. `dump()` and
`dump_key()` share `dumper._prepared` (the dumper class with its representers, and the object as it is handed over)
and `_DUMP_OPTIONS`, so a rule of the dump cannot reach one and miss the other. Two equal keys mean the same text:
the text is written from the node tree, from which nodes are met twice and from the dumper's options; the key holds
the first two, and the third is shared.

Rejected:

- Comparing the in-memory marker document (`to_markers`): five to nine times faster again (2.8 µs against 26 µs for
  one small object), but a second reading of the object beside the dumper's. Measured: it read one list held in two
  slots and two equal lists as the same, where the text differs by an anchor, and it does not see a registered
  spelling (§23). A consumer that names data by the answer cannot take a reading that may differ from the text.
- The C emitter of libyaml: the text is a hash's input, and two emitters need not agree byte for byte.

**Consequences.**

- Measured: 23 µs for the object of four settings, 67 µs for the list of five. About 10 µs of every key is building
  the dumper class and its representers, as `dump()` does on every call.
- A key is not text: it is not the same between two versions of confluid or of PyYAML, so nothing lasting is named
  by it.
- The guarantee runs one way: equal keys, equal text. Two different keys were two different texts in every case
  tried, and a caller that must know compares the texts.

**Example.**

```python
key = dump_key(step, qualified=True)
step.taps = 63
dump_key(step, qualified=True) != key          # True, and dump() would write another text
```

**What you may change.** How a key is made faster, behind the same function (a dumper class kept between calls).
Not its source: a key stays the dumper's own represented document, never a second walk of the object, and never a
name that lasts. Pin: `tests/test_dump_key.py`.

---

## 39. An advertised schema writes a definition out once

**Context.** `sanitize_schema` removes `$ref` / `$defs`, which strict function-calling APIs refuse, by inlining.
Inlining a definition in full at EVERY reference multiplies it by its uses, and by the uses of whatever holds it, at
every level of nesting. Measured on a real tool schema offering a choice among some 300 configs, with references
nested 13 deep and one definition referenced 48 times: 2.9 MB as built (1236 definitions) became 77 MB, in 322 s,
on every listing of the tools, so a client gave up before it had the list. The cost grows with the registry behind
the choice, not with a change of code.

**Decision.** A definition referenced more than once is written out in full where it first appears, and each later
appearance is a stand-in (`llm_schema._stand_in`): `{"type": "object", "title": <name>, "description": "<name>:
written out in full where it first appears in this schema"}`.

- The full write-out carries the same `title`. The name is the definition's key in `$defs`, never its title: two
  classes named alike in two modules share a title, and pydantic gives them two keys.
- A stand-in keeps what its own slot says: a description (the note goes after it) and a default.
- A definition referenced once is inlined in full and is not retitled. `_repeated` counts over what the schema
  reaches, each body read once.
- Pydantic's `allOf` wrapper around one `$ref` is read as that `$ref` with its siblings, so the name survives there
  too.

**Consequences.**

- The advertised schema's size follows what the schema defines: the measured one is 2.9 MB in 0.3 s. It is still as
  large as its definitions together, and only its author can make that smaller.
- A schema that repeats no definition is unchanged byte for byte.
- A reader that needs a repeated definition's fields in a later slot looks them up under its name in the same
  schema. A client that validates a call against the advertised schema accepts any object there; the server still
  validates against the full model (`sanitize_schema` rewrites the advertised schema only).
- Which appearance is the first is the order the schema is walked in: its properties in order, depth first.

**Example.**

```python
class Inner(BaseModel):
    x: int = 0

class Outer(BaseModel):
    left: Inner
    right: Inner

safe = sanitize_schema(Outer.model_json_schema())
safe["properties"]["left"]["properties"]["x"]     # {"default": 0, "title": "X", "type": "integer"}
safe["properties"]["right"]                       # {"type": "object", "title": "Inner", "description":
                                                  #  "Inner: written out in full where it first appears in this schema"}
```

**What you may change.** The stand-in's words, and what else a stand-in keeps of its slot. Not: a definition
inlined at every reference, or a stand-in named by a title, which two definitions may share and which then points at
neither. `sanitize_schema` stays pure and stdlib-only. Pins, in `tests/test_llm_schema.py`:
`::test_a_definition_used_twice_is_written_out_once`,
`::test_the_written_size_follows_the_definitions_not_their_uses`,
`::test_two_definitions_of_one_title_are_told_apart_by_their_names`,
`::test_a_definition_used_once_is_written_exactly_as_before`,
`::test_a_stand_in_keeps_its_name_under_the_allof_wrapper`.

---

## 40. The schema mirror builds for every legal signature

**Context.** `to_pydantic(cls)` mirrors a constructor as a pydantic model: validation reads it at construction, and
a form or a tool schema is rendered from it. A constructor may legally take what pydantic cannot describe: a
callback, a tensor, a parameter named `_scale` or `model_config`, an iterator that may be consumed once. A mirror
that fails for one such parameter takes the whole class out of validation and out of every schema.

**Decision.** The mirror degrades the one parameter it cannot describe and keeps the rest.

- **A leaf pydantic cannot put in a JSON schema.** An abc `Callable` and a non-runtime-checkable `Protocol` become
  `Any`; so does a `torch` / numpy type or a generic whose origin is one (`_OPAQUE_TOP_MODULES`). Any other
  unschemable leaf becomes `Annotated[T, WithJsonSchema({})]`, decided by `_json_schemable`. `Field` constraints
  are kept.
- **A name pydantic refuses as a field** (a leading underscore, a `BaseModel` attribute) gets a mangled field name
  with the real name as its alias. `field_name_for` is the one reverse map.
- **A kind whose contract permits a generator is not validated,** since validating would consume it.
  `_ITER_TYPES_AS_ANY` holds those only: `Iterable`, `Iterator`, `Generator` and their async twins. `Sequence`,
  `Mapping`, `Collection` and `Container` validate to a re-iterable list or dict and keep their element type.
- **Range marks** on a container's outer annotation are relocated to its numeric elements
  (`_spread_range_marks_into_container`, through `Optional` / `Union`).
- **A marker default** publishes its plain form; one that is not JSON-clean is left out silently.
- **One model per class across threads:** a lock-free `_MODEL_CACHE.get()`, the build under an `RLock`, reentrant
  on purpose (a nested field re-enters, §29). `to_pydantic.cache_clear` stays.

**Consequences.** A new unschemable type is handled by `_json_schemable`, never by widening `_OPAQUE_TOP_MODULES`.
A new member of `_ITER_TYPES_AS_ANY` must pass the test "does its contract permit a generator?".

**Example.**

```python
@configurable
class Reader:
    def __init__(self, on_done: Optional[Callable[[int], None]] = None, _scale: int = 1,
                 items: Iterable[int] = ()) -> None: ...

model = to_pydantic(Reader)
sorted(model.model_fields)                        # ['items', 'on_done', 'scale_']
model.model_fields["scale_"].alias                # '_scale'
field_name_for(model, "_scale")                   # 'scale_'
sorted(model.model_json_schema()["properties"])   # ['_scale', 'items', 'on_done']
```

**What you may change.** How one more kind of parameter degrades, with a test that its class still gets a model.
Not: a parameter the mirror cannot describe costing the class its model, a kind that may be a generator being
validated, a bare `lru_cache` for the model cache. Pins: the N-numbered groups and
`::test_a_validated_sequence_is_re_iterable_while_an_iterable_is_not` in `tests/test_pydantic_export.py`;
`tests/test_concurrency.py::test_concurrent_first_calls_to_to_pydantic_hand_out_ONE_model_class`.

---

## 41. A dump writes every value, also one equal to its default

**Context.** A dump is read as the record of a run and reloaded to rebuild its graph. A dump that left out the
values equal to their defaults would be shorter, and would change meaning whenever a default changed: the reloaded
graph would take the new default, and the record would no longer say what ran.

**Decision.** `dump()` writes every slot's value, constructor parameters and `__init__`-body slots alike, and names
each class as the registry does. `dump()` → `load()` rebuilds an identical graph.

- **Names.** A target's name comes from the registry (`dumper._target_name`, both branches: `registry.key_for`
  first, the dotted path as fallback, a string verbatim). `dump(qualified=True)` uses the importable path except
  for `<locals>` / `__main__` classes; `hydraide` never passes it.
- **Body slots** are dumped, owner-filtered (`dumper._dump_slots`). A body slot rebinding the object's own method
  is not dumped.
- **A `**kwargs` class's** captured extras are emitted.
- **`None`** is omitted only when the default is also `None`.

**Consequences.**

- Every new feature gets a test that dumps and reloads.
- Accepted cost (user triage): a non-`@configurable` base's attribute stays settable, but only a value the
  document set during `load()` reaches the dump (through `__confluid_extra__`).

**Example.**

```python
@configurable
class Step:
    def __init__(self, taps: int = 31, window: Optional[str] = None, out: Path = Path("runs")) -> None:
        self.taps, self.window, self.out = taps, window, out
        self.gain = 1.0

print(dump(Step()))
# _target_: Step
# taps: 31
# out: runs
# gain: 1.0
```

**What you may change.** How a value is spelled (§23), and which defaults a marker's dump may add (§36). Not: a
dump of "only what differs", or a class name from anywhere but the registry. Pins: the F3, qualified, body-slot and
N1 groups in `tests/test_dumper.py`.

---

## 42. A source file rewritten after its import is refused by name

**Context.** The body slots of a class are read with `inspect.getsource`, which opens the file on disk at the line
the LOADED code was compiled from. A test run of a consuming project ran while three source files of an editable
install were rewritten: 19 tests failed with `does not build: TokenError: ('unterminated string literal (detected
at line 73)', (73, 66))`, which names no file. The same stale read is quieter when the line lands elsewhere.
Measured with a three-line class rewritten after its import: a file shorter than the constructor's line, or
other code on it, gave NO body slots; another function landing on the line gave THAT function's attributes as the
constructor's slots.

**Decision.** `introspect._source_text` is the one read, for `scan_init_body` and for `init_source_available`. Where
the function's file exists, its present text is parsed (once per version `linecache` holds) and must define a
function of the code object's name, inside classes of its names, starting on `co_firstlineno`; else
`SourceChangedError` names `file:line`.

- Whether the read itself raised does not decide: a read that fails over a text still holding the definition is "no
  source".
- Judging by the text read alone is not enough. Measured over three rewritten modules: constructors that landed on
  ANOTHER class's `__init__` read as their own.
- Functions around the class are not compared: a `global` declaration drops them from a code object's name.
- A definition outside every class is accepted under the code object's bare name, since a function patched onto a
  class takes the class's name there. Measured: without this, fastai's `@patch def __init__` on `pandas.DataFrame`
  was refused.
- A lambda has no `def` to look for. A file that is gone, or whose content cannot be decoded, is "no source".
- An EMPTY file has lost the definition, although before Python 3.13 `linecache` answers no lines for it (measured:
  3.12.13 `[]`, 3.13.14 `['\n']`).

**Consequences.**

- A long-running process whose files changed says so and what to do. Nothing is reloaded or retried.
- Not seen: a rewrite that leaves the same method of a same-named class (or a function of that name outside any
  class) starting on the line, whatever it changed in the body or after it. The file is then read as it is.
- Every file holding a scanned constructor is parsed once more.
- The error is not cached, so every read of a stale class raises again.

**Example.**

```python
scan_init_body(Run.__init__)   # runs.py edited above Run since the import
# SourceChangedError: …/runs.py:214: Run.__init__ is no longer there: the file changed after it was imported.
#                     Restart the process to load the file as it is now.
```

**What you may change.** The words of the message. Not the refusal: "no body slots" for a stale file drops settings
without a word. Pins: `tests/test_introspect.py::test_a_source_rewritten_since_its_import_is_refused_by_name`,
`::test_an_unchanged_file_is_never_called_changed`.

---

## 43. Go to definition finds a class by name in its file as it reads now

**Context.** `inspect` answers where a class or function is from the line recorded when the module was imported.
The editor's helper (§37) lives for the whole window, so every edit made after the first lookup is made under it.
Measured on Python 3.13.14 against a running `--serve`, asking `inspect`, the class's file edited between two
requests: two lines added above, another class added above, or a docstring grown over the old line gave a WRONG
line (`LR = 0.1`, `class Callback:`); an old line that closed a docstring gave `TokenError`; a renamed class
answered whatever stood on the line; a file grown shorter said "has no source file".

**Decision.** `resolve_target` reads the file's current lines and finds the definition by name with `ast`
(`introspect.walk_definitions`, the walk §42 uses): a function by the name its code was compiled under
(`co_qualname`, so a reassigned `__qualname__` does not hide it), a class by `__qualname__`. The recorded line only
chooses between several definitions of one name.

Names that are not as written:

- A `global` declaration drops the functions around one from its name.
- A function patched onto a class takes the class's name in its code object. It is accepted as a function outside
  every class, and only where the file defines no such class, so a method taken out of its class never answers a
  function that shares its name.
- A class renamed at run time, or given a `__module__` of another file, is found through its own methods, whose
  code names the statement and file they were compiled in: only methods below the recorded line, and all agreeing,
  so a borrowed method leads nowhere. Found by comparing with `inspect` over unchanged files: by name alone,
  factory-made classes renamed after their `class` statement were lost (`torch`'s `OpaqueUnaryFn_sqrt`, `mlflow`'s
  artifact sources).
- A lambda has no name: its recorded line, while that holds a `lambda`.
- A file that does not parse (half typed) answers only a header written exactly once in it.

No definition gives no target, and the reason names both causes it cannot tell apart (the file changed, or the name
was set at run time). A class carrying no recorded line (before Python 3.13, or made without a `class` statement)
reads "has no source file".

Rejected: refusing as the constructor scan does (§42) and asking for a restart. A restart imports every entry point
again (73 s, §37), and going to a definition wants the file as it is, where reading a constructor's body has to
match the code that is loaded.

**Consequences.**

- An edit above, or a move within the file, is followed without a restart.
- Not followed: a definition moved to ANOTHER file while the helper runs. Of several definitions sharing one name,
  the one nearest the recorded line is taken.
- Each lookup parses one file.

**Example.**

```python
resolve_target("Trainer")     # Resolution(Location(".../trainers.py", 41), None)
# two lines are added above `class Trainer`, the process keeps running
resolve_target("Trainer")     # Resolution(Location(".../trainers.py", 43), None)
# the class is renamed
resolve_target("Trainer")     # Resolution(None, "'Trainer' is not defined in .../trainers.py by that name: the file
#                               changed after it was imported, or the name was set at run time. ...")
```

**What you may change.** The words of the reasons; more ways to recognise a definition, each with its test and with
the removed-method pin still passing. Not: the recorded line as the answer. Pins, in `tests/test_locate.py`:
`::test_a_definition_is_found_in_the_file_as_it_is_now`,
`::test_a_removed_method_never_answers_a_function_of_the_same_name`,
`::test_a_class_renamed_at_run_time_is_found_through_its_methods`.

## 44. Native Rust implementation under `rust/` shares on-disk and wire contracts

**Context.** Mixed Python and Rust services and pipelines load the same YAML configurations, resolve the same `pkg://`
includes and `${...}` interpolations, emit identical `hydraide` documents, and honour the same `CONFLUID_VALIDATE_*`
environment variables.

**Decision.** The Rust implementation lives under `rust/` in this repository as a two-crate Cargo workspace:
`rust/confluid-macros` (`#[configurable]` proc-macro on structs, `impl` blocks with `#[output]`, and factory `fn`
items) and `rust/confluid` (the nine-pass engine, `saphyr-parser` dual-spelling YAML composer, `inventory`-backed
registry, `ObjectCell` sharing one `Arc<RwLock<T>>` across `Shared<T>` and `SharedTrait<dyn Tr>`, `dump()` /
`dump_key()`, `schema_of` / `sanitize_schema`, `document_notes`, and the optional `hydraide` binary). Layering mirrors
Python (`keys` / `error` / `report` / `validation` -> `fluid` -> `state` -> `registry` / `packages` / `merger` /
`scopes` / `resolver` -> `broadcast` -> `engine` -> `loader` / `dumper` / `configurator` / `hydraide` / `schema` /
`notes`).

**Consequences.**

- Tag-form (`!class:`, `!partial:`, `!ref:`, `!scope:`) and plain reserved-key (`_target_`, `_partial_`, `_ref_`,
  `_scope_`) configs round-trip identically between Python and Rust.
- `ObjectCell` pins metadata via `Weak<RwLock<T>>` (§16) and preserves concrete pointer identity across `Shared<T>`,
  `SharedTrait<dyn Tr>`, `dump()` anchors, and in-place `configure()`.
- Changes to YAML syntax, broadcasting precedence, scope grammar, `hydraide` emission, or `CONFLUID_VALIDATE_*`
  semantics land in both Python and Rust in one change.

**Example.**

```rust
#[configurable]
#[derive(Debug)]
pub struct Model {
    #[default = 3]
    pub layers: usize,
}

let doc = confluid::load("m: !class:Model\n  layers: 8\n")?;
let model: confluid::Shared<Model> = doc.get_typed("m")?;
assert_eq!(model.read().unwrap().layers, 8);
```

**What you may change.** Internal parser or trait glue inside `rust/confluid` and `rust/confluid-macros`, provided
dual-spelling equivalence, document-order precedence, `hydraide` idempotence, and `CONFLUID_VALIDATE_*` parity hold.
Pins: `rust/confluid/tests/parsing_and_parity.rs`, `rust/confluid/tests/scopes_includes_and_interp.rs`,
`rust/confluid/tests/broadcast_and_engine.rs`, `rust/confluid/tests/configure_dump_hydraide_schema.rs`.

## 45. A mapping's further includes are `include-<name>:` keys, each pasted where it stands

**Context.** An include is pasted at its line, and position is confluid's one precedence (a later line wins). A
graph that includes a base, overrides some of it, and must ALSO name a file that wins over both — a graph's
settings file, which recordstream has each graph name in its own last line — needs two includes at two places.
YAML keeps a mapping's keys once, so a second `include:` is a duplicate key (the refusal above), and the one-key
list `include: [base.yaml, mine.settings.yaml]` pastes both at ONE place: either the base wins over the graph's own
lines, or the settings lose to them.

**Decision.** A key that starts with `include-` (`keys.NAMED_INCLUDE_PREFIX`) is an include like `include:`
itself: every reader of the directive asks `keys.is_include_key`, and `_splice_includes` pastes each include's
documents at its own key. The name after the hyphen means nothing; it keeps the keys apart, so the file stays one
any YAML reader accepts. No new precedence rule: each include does exactly what `include:` always did. A second
plain `include:` is refused as the duplicate key it is, and the refusal names this spelling. The Rust crate does the
same (`keys.rs`, `loader.rs`).

**Why the hyphen.** `include` is read in every position, a class's block included, and a class's parameters are
keys there. A parameter may be called `include_data`; none can hold a hyphen. A rule matching every key that
starts with `include` would have read such a setting as a file to paste.

**What you may change.** Nothing about which keys match: widening the rule past the hyphen turns settings into
directives, and a repeated ordinary key stays a lost value.

## 46. `${here}` is the folder of the file it is written in

**Context.** A config that names data lying beside it had to name it absolutely: a relative path in a value is read
from the working directory, and no placeholder gave the file's own folder. A folder of such configs could not be
moved. rederai's workspaces are one: dataset graphs that read each other, run as files by recordstream in a process of
its own, so whatever names the folder has to be in the file and need nothing set around it.

**Decision.** `${here}` is the folder of the file the placeholder is written in; `${here:<path>}` is a path from it,
joined and normalized. `resolver.fill_here` fills both in on a file's parsed document, called from
`loader._load_config_file` before the file's includes are pasted in. The Rust crate does the same (`resolver.rs`,
`loader.rs`).

**Why at the read and not at pass 6.** An include is pasted into the document that names it, and the pasted values
carry no file. At pass 6 every `${here}` would be the top document's folder, or a file would have to be carried on
each string. This is the reason an activated block's `include:` is anchored while its file is known
(`_anchor_deferred_include`). It is not a second interpolation pass: it fills one name, before anything is merged.

**Consequences.**

- `load(x, until="raw")` carries the path, not the placeholder. An editor that writes a document back edits the
  file's text, as it must for its remarks.
- A value read from no file is refused at pass 6. Taking the working directory, as a relative `include:` in a text
  does, would name a folder the author never meant.
- `dump()` writes the absolute path (§7, interpolation burns in). Whoever writes a file that is to move writes the
  placeholder itself.
- A `$` in the folder's name is written `$$`, since pass 6 still reads the text.

**What you may change.** The message's words. Not: filling it in later than the file's own read, or a default folder
for a value with no file. Pins: `tests/test_here.py`, `rust/confluid/tests/scopes_includes_and_interp.rs`.
