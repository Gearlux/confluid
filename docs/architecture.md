# Confluid architecture

The *why* behind confluid's mechanisms. The user-facing documentation
([README](../README.md), the per-topic `docs/*.md`) shows **how to use** each surface; this
document records **why the surface is shaped the way it is** — so a reader who asks "why does
this behave like that?" finds the answer here instead of reverse-engineering it from git
history.

Maintenance rules:

- Every record keeps the five elements **Context → Decision → Consequences → Example → What you
  may change**, dated (see the workspace `AGENTS.md` → "Architecture Decisions Are Documented").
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

*2026-08-01*

**Context.** A keyed scope selects a variant: `--scope task=classification` splices the
`!scope:task=classification` block. Resolution was purely *positive* — `_is_active` compared
each block against the activation map, active blocks spliced, everything else dropped. A value
matching **no** block was therefore indistinguishable from passing no scope at all: the
document's unscoped keys applied and the load succeeded.

That silence is expensive in exactly the situation scopes exist for. A consuming CLI that maps
a subcommand or flag onto a scope value has two independent spellings of the same name — the
one the user types and the one the config declares — and nothing compares them. A typo, a
backend the config had no block for, a value renamed on one side only: each ran the *default*
configuration and reported success. The failure surfaces much later, as artifacts that look
right until someone checks which variant produced them.

The check cannot live in the consumer. A CLI knows what the user typed but would have to parse
the YAML to learn what the document offers — which is confluid's job, and confluid already
walks every block during resolution.

**Decision.** `resolve_scopes` opens with `_check_active_values_are_declared`. An active keyed
scope whose **dimension is declared** by positive blocks, with a **value none of them carries**,
raises `ScopeError` listing the values that do exist.

The rule is narrow, and three neighbouring cases stay silent by design:

| Situation | Outcome | Why |
|---|---|---|
| dimension not declared at all | inert no-op | lets a CLI pass a dimension unconditionally while a config grows into it |
| dimension not activated | the unscoped keys apply | that is what "default" means |
| dimension has any `!notscope:` block | every value accepted | a negation is activated by every value *except* the one it names, and deactivated by that one — both outcomes are meaningful, so nothing can be rejected |

That last row is not a concession; omitting it breaks the negation semantics outright. The
first implementation did omit it, and `task=classification` activating a
`!notscope:task=segmentation` block — the documented core of the unset-⇒-active convention —
started raising (pinned by `tests/test_scopes.py::test_notscope_keyed_active_when_value_differs`).

**Consequences.**

- **`discover_dimension_values` reports POSITIVE values only.** A dimension declared solely by
  negated blocks maps to an *empty set*: the key survives (it is a real dimension a CLI must
  bind) but there is nothing to *select*. Reporting the negated value would name the one value
  that does not select the block.
- **The walker is single-sourced.** `_walk_dimensions` returns
  `(positive values per key, keys carrying a negation)`; `discover_dimensions`,
  `discover_dimension_values` and the check all read it, and `discover_boolean_scopes` reads the
  bare names the same walk collects on its side channel. This module has a history of walkers
  drifting apart — `discover_dimensions` once traversed `Fluid.kwargs` while `_resolve_value`
  did not, so a CLI advertised a dimension flag whose block resolution then ignored it.
- **Discovery reads the RAW document.** By the time `load()` returns, the blocks have been
  spliced away and there is nothing left to discover. Callers pass `load(..., until="raw")` or
  `yaml.load(..., Loader=ConfluidLoader)`.
- **Breaking for a config relying on fall-through.** A "default" variant a consumer names
  unconditionally must now be *declared*. That cost is the point: the document states which
  variants it supports instead of leaving it to be inferred from what does not crash.
- **`default_scopes:` closes the asymmetry that left (2026-08-18).** Declaring the default
  meant a block that restated what the unscoped keys already said — the top level *was* the
  default backend, and a `lightning: !scope:framework=lightning` block existed only so
  `--framework lightning` was a legal value. A top-level `default_scopes: [framework=lightning]`
  is the value a KEYED dimension takes when the caller names none, filled in per dimension by
  `normalize_active` (a caller value wins), read by the loader beside `scope_aliases:` before
  pass 4 and stripped with it. It goes through THIS record's check, so a typo'd default raises
  the same error. Two rules keep it a default and not a switch: it is **keyed only** (a boolean
  scope has no value the caller could override, so as a default it would be always-on — the
  refusal names `!notscope:` as the spelling for "active while unset"), and it is **static** —
  never a `${...}` value, for the reason [the lifecycle](lifecycle.md) gives (a `${a.b}` may
  read a key an active block provides, so activation must settle before interpolation).
  Consequence for consumers: every backend is a block and no top-level key is privileged;
  `hydraide emit` with no `--scope` emits the defaulted variant.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- A scope block is a tag (`!scope:` / `!notscope:`) or a reserved key (`_scope_` / `_notscope_`
  with a mapping), activated by `scopes=`. Plain dict keys are never scopes.
- `ScopeBlock.dims` is `Dict[str, Optional[str]]`, all of which must match; never back to one
  key/value pair. The wrapper key is inert and must stay so.
- A list whose FIRST item is a `_scope_` mapping is a scope block (the only way to write a
  conditional list item); the first item is the condition only; `seq_constructor` builds a NEW
  `ScopeBlock` per sequence. Never add a body key. (`tests/test_plain_format.py::test_a_key_beside_the_scope_marker_in_a_list_block_is_refused`,
  `::test_an_anchored_scope_marker_reused_in_two_lists_keeps_each_body`)
- A dimension value YAML reads as a boolean is refused with a quote-it message.
- The three walkers — `scopes._walk_dimensions`, `scopes._resolve_value`,
  `loader._process_includes_recursive` — must agree on node kinds (dict, list,
  `ScopeBlock.contents`, `Fluid.kwargs`). Add a kind to all three.
- An active keyed scope must name a declared value; a bare activation of a keyed-only dimension is
  refused; a dimension that also has a boolean block accepts the bare name. The three exemptions
  of §1 stay. A bare activation no block, alias or ancestor declares is refused after the settle
  loop (`scopes.refuse_undeclared_bare_scopes`, each pass gathered by `DeclaredScopes` BEFORE it
  resolves — never judged on the raw document, which misses a scope block's include); an
  undeclared KEYED dimension stays inert (§1 amendment 2026-10-30, user ruling).
  (`tests/test_undeclared_bare_scope.py`). `discover_dimension_values` reports positive values only (a negation-only dimension →
  empty set — do not "fix" it) and takes the RAW document. (`tests/test_scopes.py`)
- **`default_scopes:` is static and keyed-only.** `scopes.default_scopes(raw)` is the one reader;
  `normalize_active` fills it after the caller's list; it passes the declared-value check (no
  bypass); a bare name is refused; it is never interpolated. `scopes.METADATA_KEYS` is the one strip
  list. (the `default_scopes` group in `tests/test_scopes.py`)

**Example.**

```python
from confluid import ScopeError, discover_dimension_values, load

raw = load("experiment.yaml", until="raw")
discover_dimension_values(raw)          # {"task": {"classification", "segmentation"}}

load(raw, scopes=["task=classifcation"])
# ScopeError: No scope block matches task='classifcation'. This document declares task
# with: classification, segmentation. Either use one of those values, or add a
# `!scope:task=classifcation` block.
```

```yaml
default_scopes: [task=classification]     # what a bare load() picks; `--task segmentation` wins
cls: !scope:task=classification
  head: classifier
seg: !scope:task=segmentation
  head: decoder
```

**What you may change.** Widen the *message*, not the rule. Each of the three exemptions
prevents a real regression, and narrowing any of them turns a working pattern into an error at
load time for every consumer at once. A new discovery view belongs on `_walk_dimensions`, never
in a fourth traversal.

**Amendment 2026-10-30 — a bare name that switches nothing on is refused (user ruling).** The
"dimension not declared at all" row covers KEYED activations only: `--scope framework=keras`
against a config with no `framework` blocks stays inert, so `--framework <name>` still works on a
single-backend config. A BARE activation (`--scope val`) is refused when, after every include is
opened and every scope pass has run, no block declares the name, no `scope_aliases:` entry names
it and no ancestor of a dotted name (`prod` for `prod.gpu`) is declared. Context: `recordstream run
iq/nr.yaml --scope vla` built the train split (800 records) and exited 0. A bare name has no
"config grows into it" use: no caller passes a bare scope to a config that lacks it. The check
runs at the end of `loader._settle_scopes_and_includes`, which gathers each pass's declarations
before resolving them (`scopes.DeclaredScopes`): a name an active block's own include declares
exists only in a later pass, which is why it cannot be judged on the raw document — a front end's
raw-document check refused that name and every alias.

```
$ recordstream run config/signal_detection/iq/nr.yaml --scope bogus
Error: No scope block declares 'bogus' (the scopes of /…/config/signal_detection/iq/nr.yaml: quickstart, quickstart_val, val)
```

The refusal names the file the document was read from; for parsed input, the files its blocks
are written in. Known limit: a misspelt dimension NAME (`--scope tsk=val`) stays inert, as the
keyed row says. **What you may change:** the message. Not the keyed exemption. (Pin:
`tests/test_undeclared_bare_scope.py`.)

---

## 2. `flow()` finishes the object, whichever way it arrived

*2026-08-02*

**Context.** Two promises about `flow()` were narrower in the code than in the docstring, and
both gaps had the same shape: they were invisible at the call site and surfaced somewhere else.

*Auto-solidification.* The documented contract is "domain code does not need to manually trigger
solidification — `flow(model)` handles it transparently". It held only on the marker path:
`flow()` opens with an idempotency check that returns any already-live object, and
`_maybe_solidify` ran after *construction*, below that return. So an object that reached the
slot already built — `!class:Model()` (eager, parens), or one handed in from Python — was
returned with its lazy state never finalized. Nothing raised. The consequence landed one step
later and read as an unrelated bug: an optimizer flowed with `params=model.parameters()` got an
empty parameter list, because the backbone `solidify()` would have built did not exist yet.
Consumers papered over it with `build = getattr(model, "solidify", None); build and build()` at
the call site — hand-rolling the engine's own hook because the engine declined to run it.

*Runtime injection.* A marker carries **kwargs** only, because a YAML tag can express nothing
else, and `flow(node, **runtime_kwargs)` matched that shape. But the constructor being deferred
is somebody else's, and a target may take its inputs **positionally** — a variadic
`DataLoaders(*loaders, path=…, device=…)` has no keyword for them at all. Such a slot simply
could not be deferred: `PartialClass(DataLoaders)` had no way to receive the loaders, so callers
constructed it inline and every knob beside the inputs (`device`) became unreachable from
config. The deferral mechanism failed on a signature shape, not on a semantic distinction.

**Decision.** `flow()` covers both.

1. The idempotency return calls `_maybe_solidify(obj)` before handing the object back, so the
   hook fires whichever way the object arrived. It still honours the `suppress_solidify` flag,
   so `flow(obj, solidify=False)` / `load(..., solidify=False)` leave a live object inert
   exactly as they leave a constructed one.
2. `flow(obj, *runtime_args, solidify=True, **runtime_kwargs)` threads positional args to the
   call: `target(*runtime_args, **merged_kwargs)`. They are runtime-only — never stored on a
   marker, never round-tripped by `dump()` — which is the same status the `params=` / `dataset=`
   kwargs already had.

**Consequences.**

- **`solidify()` must be idempotent.** It always could be called twice (two `flow()` calls on
  one marker), but a live object now makes that the *normal* path. The convention the lazy-init
  rules already require — build once, cache, return the cache — is what makes the re-fire free.
  A hook with side effects per call is now wrong in a way it was only latently wrong before.
- **`_ctor_params` drops `VAR_POSITIONAL` names.** `inspect.signature` lists `*loaders` under the
  name `loaders`, so a config key of that name passed the kwarg filter and reached the call as a
  keyword — where Python rejects it. The name can never be passed by keyword, so it is not a
  keyword slot.
- **Positional args suppress marker memoization**, for the reason runtime kwargs already did:
  they override the stored spec, so the result is not the shared object the marker names.
- **One path cannot take them.** A registry-*configurable* bare type (`flow(MyClass, …)`)
  materializes through a synthesized marker so broadcasting applies, and a marker is kwargs-only.
  That raises `ConstructionError` naming the two ways out rather than silently dropping the args.
- **Live objects drop them**, matching the existing convention for runtime kwargs. This is what
  keeps `flow(slot, train, valid)` safe when a config wired a live object into that slot.
- **`configure()` finalizes AFTER applying, never before** *(2026-08-10)*. The pass-through
  solidify reached the configure walk through its pre-existing `flow(obj)` call — which had been
  a no-op for live objects — so every object was finalized BEFORE the pass applied its values:
  an unsolidified object baked its **pre-configure** state (measured: `configure(m,
  {"width": 32})` left `backbone(width=8)` where the load path builds `backbone(width=32)`),
  and idempotency then kept it. The walk now flows with `solidify=False` and re-fires the hook
  post-order, once the object and its subtree carry the new values — the load path's ordering
  (children final, own config final, then finalize). An object solidified before the call keeps
  its built state: the hook re-fires but idempotency holds, which is the contract — fresh
  derived state after reconfiguration is the recompute-property convention's job, not
  `solidify()`'s. Pins: `tests/test_configurator.py::test_configure_applies_values_before_solidify_fires`
  / `::test_configure_does_not_rebuild_an_already_solidified_object`.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **A target may be ANY callable** — class or builder function — for markers, `flow()`,
  `@configurable` and `register`. `register()` stays validation-free but carries `broadcast=False`,
  `broadcast_attrs` and `strict_attrs`. Marker-target normalization goes through
  `broadcast._settability_target`, never inlined. (`tests/test_callable_target.py`, the D6 pair in
  `tests/test_cross_path_pins.py`)
- **Solidify:** `flow()` calls `solidify()` on what it returns, the idempotency return included;
  `solidify()` is idempotent and takes no arguments; `solidify=False` suppresses it for the subtree.
  An expensive dataset-walking construction goes in an explicit `initialize()` called from `run()`,
  not in `solidify()`. (`tests/test_fluid.py::test_flow_solidifies_a_live_object`,
  `::test_flow_idempotent_returns_the_same_object_and_refires_the_hook`) §2.
- **Positional channel:** `flow(node, *args, **kwargs)` → `target(*args, **merged)`. Positional
  args are runtime-only — never stored, never dumped; give the target a keyword instead. An
  ADDRESSED key naming a `*args` parameter is refused via `broadcast.refuse_if_variadic_name`
  (called from `engine._apply_post_init_attrs` and `_MergeSink.unknown`); BARE keys stay exempt;
  a `**kwargs` name is never refused. (the positional group in `tests/test_fluid.py`, incl.
  `::test_a_BARE_key_colliding_with_a_variadic_name_still_loads`) §2.

**Example.**

```python
class Loaders:                                  # somebody else's variadic signature
    def __init__(self, *loaders, device=None): ...

@configurable
class Model:
    def __init__(self, width: int = 8):
        self.width, self.backbone = width, None  # ctor does no functional work

    def solidify(self):                          # build once, cache, return the cache
        if self.backbone is None:
            self.backbone = build_backbone(self.width)
        return self.backbone

slot: Partial[Loaders] = PartialClass(Loaders, device="cuda")   # config owns the knobs
flow(slot, train_dl, valid_dl)                            # the run owns the inputs

model = Model(width=16)                          # never went through a marker
flow(model)                                      # ...still built: parameters() is ready
```

**What you may change.** The positional channel is deliberately runtime-only — do not add a way
to *store* positional args on a marker. Round-tripping is built on `dump()` emitting keyword
kwargs a tag can carry; positional args have no names, so a stored one could not be dumped,
diffed, or overridden by key. If a target's positional inputs need to come from config, give the
target a keyword.

---

## 3. One precedence rule, in one module

*2026-08-03*

**Context.** Confluid has a single precedence rule — values apply in document order and the
last spec wins — and it was implemented twice. Once in the engine, merging a document onto
markers before construction; once in the post-construction configurator, applying the same
document to live objects. Two implementations of one rule is a standing invitation to drift,
and they drifted.

Four divergences were measured in a single day, all in the same shape and three of the four
silent:

| | engine | configurator |
|---|---|---|
| a mapping at a *declared* key | value (own kwargs) / routing (named block) — inconsistent with **itself** | recursed *into* the marker |
| a `PartialClass` in the eager-flow branch | excluded | **included** — deferred slots built eagerly |
| a bare key → a deferred slot | merged into the marker's kwargs | applied to a throwaway, discarded |
| ordering | positional | none — the bare key won either way |

Each produced a plausible-looking run. A trainer's `optimizer: {lr: 0.5}` left the code default
and trained at the wrong rate; a `!lazy:` slot was constructed without the runtime argument it
exists to wait for. Nothing raised, and nothing appeared in the log. (The configure-path
recursion in the first row was even locally plausible: a `Fluid` reports
`__confluid_configurable__`, so the marker looked like a live configurable child — attributes
were set on the marker object, where nothing reads them.)

A fifth divergence was a matter of time. The fault is not carelessness — it is that two files
had to agree on a rule neither of them owned.

**Decision.** The rule and its machinery live in **one module**, `confluid/broadcast.py`, which
both callers import: the scope tags, the tagged view, the ordered merge, the child-view splice,
the accept-lists, and the settability predicates. The layering is

    fluid → state → broadcast → engine → loader

`broadcast` **materializes nothing** — no `flow`, no `_flow_recursive`. That prohibition is not
tidiness; it is what makes the dependency one-directional and therefore what makes the module
importable by both the marker path and the live-object path. Code that needs to *build* an
object belongs in `engine`.

`state` exists for one reason: the ordered merge reads the ambient `ConfigurationReport` off the
engine's `ContextVar`, so leaving that state in `engine` would have made the two modules import
each other. Lifting it is the smallest cut that breaks the cycle.

**Consequences.**

- `engine.py` went from ~2,300 lines to ~1,200. That is an effect, not the goal — a 2,300-line
  module with one owner would have been fine.
- Every moved name **with users** is re-exported from `engine`, so no existing import breaks;
  zero-user private names are pruned as they are found (sixteen so far — five on 2026-08-08,
  three on 2026-08-09, eight on 2026-08-10 — plus `loader`'s blanket compat block and
  `fluid.__getattr__`'s `cast` arm; the CHANGELOG lists them). "Has users" is verified across
  Python, YAML, and notebooks alike — a `.py`-only grep once called `env.load_workspace_env`
  dead while a notebook consumed it. New code should import from the real home.
- Diagnostics from the merge now originate in `confluid.broadcast`. A test that captures them by
  monkeypatching a logger must target that module; four did and were updated.
- The divergences above are now unrepresentable rather than merely fixed. That is the whole
  return on the change.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- An instance-name block matches the ctor-default `name` on load (`broadcast._receiver_for_target`);
  an explicit `name:` or a non-str default opts out.
  (`tests/test_broadcast_scoping.py::test_an_instance_name_block_matches_the_ctor_default_name_on_load`)
- A typo'd ADDRESSED key on an unregistered target warns (located) and records
  `unknown-attribute`; a BARE key reaching one is skipped at TRACE. `register()` the class to
  accept extra keys. (`tests/test_instantiate.py::test_a_typo_on_an_unregistered_target_is_dropped_AUDIBLY`,
  `::test_a_BARE_key_reaching_an_unregistered_kwargs_target_is_dropped_SILENTLY`)
- The reference-kwarg deferral catch is `ReferenceResolutionError`, never `ValueError`.
- **Position is the only precedence.** Every source of a value competes on position; `_yaml_loc`
  is a diagnostic and is never read for precedence.
- **A `**kwargs` constructor** accepts everything; what its CONSTRUCTOR receives follows the
  addressing: an addressed key (a marker value included) or a runtime kwarg is an argument, a bare
  cascading key is a post-init attribute — and a bare sweep restating an addressed key takes it to
  the attribute channel (BC14, user ruling 2026-08-20). Never feed bare keys to the constructor.
  (`tests/test_broadcast_scoping.py::test_var_keyword_class_receives_every_bare_key`, the BC14/BC15
  groups) `broadcast="declared"` closes the list to the declared/scanned slots without changing
  constructor routing. (`tests/test_broadcast_declared.py`) §22.
- An addressed LIST at a declared key is a value whatever the annotation; cascade lists stay
  filtered; the same-target guard's drop logs TRACE. (the BC16/BC17 groups in
  `tests/test_broadcast_scoping.py`)
- Pins for the whole section: `tests/test_document_order.py`, `tests/test_broadcast_scoping.py`,
  `tests/test_broadcast_wrapper_override.py`, `tests/test_cross_path_pins.py`, the four parity
  files (`test_basic_parity` / `test_names_parity` / `test_parity` / `test_transforms_parity`).

**Example.**

```python
# both paths, one implementation
from confluid.broadcast import _prepare_kwargs        # engine: markers, pre-construction
from confluid.broadcast import _get_acceptable_keys   # configurator: live objects
```

```yaml
lr: 0.9                              # a document-wide default ...
runnable: !class:Trainer()
  optimizer: !lazy:AdamW(lr=0.5)     # ... overridden per-slot below it   -> 0.5
```

Move the bare `lr:` below the block and it wins instead. Four spellings reach that slot —
a marker, a mapping, a dotted key, a class-name block — and all four order identically,
because one module decides for all of them.

**What you may change.** Not the no-materialization rule: an import of `flow` into `broadcast`
re-creates the cycle and, with it, the pressure to keep a second copy of the rule somewhere
convenient.

A reasonable review of this module recommends splitting it further — scope types, predicates,
and merge engine as three files — on the strength of its size (~1,100 lines when this record
was written; ~1,900 today, which changes the number and not the argument). **Do not, without a
stronger reason than size.** The three parts are not three concerns; they are one rule and its
vocabulary, and the failure this record exists to prevent came from that rule living in more
than one place. Split it when a *seam* appears — a part with its own callers and its own
invariants — not when a line count crosses a threshold. If the module is hard to read, the
first move is better ordering and narrative comments within it.

The AST scan behind post-init slot discovery (`introspect.py`) is a fair target for reduction:
it is cached per class and cleared per pass, so it is not a hot-path cost, but it does read
source at runtime and needs the build-time bake step in frozen deployments. Encouraging explicit
slot declarations in new code shrinks the reliance without removing the fallback that existing
code depends on.

The permissive treatment of a ``**kwargs`` constructor is deliberate and unchanged: such a
class declares no accept-list, so confluid errs permissive and every bare key in the document
reaches it. The dangerous half is already closed — those keys land as post-init *attributes*,
never as constructor arguments, so a strict library can no longer be called with whatever the
document happens to contain. What is left is a policy question, and the answer is that the
person wiring the class up decides: ``register()`` therefore carries the same accept-list
controls the decorator does (``broadcast=False``, ``broadcast_attrs=[...]``). A class you do not
own is precisely the one you cannot fix by declaring parameters or adding a decorator, so
withholding those controls from ``register()`` had it backwards.

---

## 4. A registered name may map to more than one class

*2026-08-03*

**Context.** The registry was a flat `name -> class` dict. A second registration under a name
already taken silently replaced the first: the displaced class vanished from every picker, and
*which* one survived depended on import order — so the same program could resolve a name
differently between runs for reasons nothing in the config could express.

Two real shapes hit this, and they are not exotic:

- **The same operation per engine.** One name, two implementations, distinguished by the
  presentation/engine tag they already carry (same `category`, different `group`).
- **A library publishing one name in two roles.** Several well-known loss functions are exported
  under identical names as both a *loss* and a *metric* (same `framework`, different `role`).
  Registering both spellings replaced each
  loss with its metric namesake — invisibly, since both are legitimate configurables for the same
  task.

The naive fix — "make the name unique by convention" — pushes the problem onto every author and
fails for classes you do not own, which is exactly where the collisions come from.

**Decision.** A name maps to a **list of entries**, and the discriminator is the **full tag
tuple**, never one privileged axis:

    _entries: Dict[str, List[_ClassEntry]]   # name -> registrations, in order
    _by_key:  Dict[str, _ClassEntry]         # canonical dotted key -> entry (unique by construction)

Three decisions inside that shape carry the design:

1. **The five reverse indices store entry KEYS, not names.** A name becomes ambiguous at the
   *second* registration — an index keyed by name would have to be rewritten across five dicts at
   that moment. An entry key never changes, so the ambiguity is resolved on *read* instead
   (`_public_key`: the bare name while it is unique, the dotted key once it is shared).
2. **`list_classes()` always returns something `get_class()` accepts.** That is the contract the
   enumerate-then-look-up idiom rests on; breaking it does not raise, it silently empties pickers.
   So the returned identifier changes shape when a name becomes shared, rather than becoming
   invalid.
3. **A bare lookup of a shared name raises `AmbiguousClassError`** — a *sibling* of
   `UnknownClassError`, not a subclass. Code that catches "unknown" to fall back to an import
   must not swallow "ambiguous": the first means *try something else*, the second means *say
   which one*. Making it a subclass would have turned a question into a silent wrong answer.

**Consequences.**

- Ambiguity is disambiguated in config without spelling out a module path, via a tag selector
  on the target (`@axis=value`), resolved at flow time so it also works for a target nested
  inside another marker's kwargs.
- `key_for(cls)` is computed live, never stamped. A name becomes ambiguous when the first class
  is already registered, so a stamp taken at registration time would be stale exactly when it
  matters. The dumper asks it, so a round-trip reloads *this* class rather than a namesake.
- **A cost, and it is real:** an identifier's spelling depends on global registry state at the
  moment it is read. A document written while a name was unique holds the bare name; if an
  unrelated package later registers a namesake, that document now names an ambiguous class and
  raises. The trade was made knowingly — always emitting dotted keys would cost readability in
  every document to protect against a collision most never see — but a consumer that persists
  configs for a long time should know it exists.
- Clobbering is now a spectrum rather than a silent overwrite: the same class object re-registers
  silently (a snapshot restore does that on every bootstrap), a genuinely different class with
  *identical* tags warns and last-write-wins, and anything with a differing tag coexists.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **Per-pass caches key on the target OBJECT** (`broadcast._cache_key`), never a dotted name;
  register with `broadcast.register_pass_cache(...)`; the one clear site is
  `broadcast.clear_pass_caches()` (fired by `materialize`, `settle` and `configure()`). Every
  read is ONE `.get()`, with `broadcast._CACHE_MISS` where `None` is a real answer.
  (`tests/test_duplicate_names.py::test_same_qualname_classes_do_not_share_an_accept_list`; the X4
  group in `tests/test_concurrency.py`)
- A name maps to a list of entries; the five reverse indices store entry KEYS; the public key is
  derived on read. `list_classes()` always returns a valid `get_class` argument. Lookup: 0 → `None`,
  1 → the class, N → `AmbiguousClassError` (a SIBLING of `UnknownClassError`). `resolve_class` is
  non-raising by default; `strict=True` only where a class is about to be built or settled — the
  construction funnels `_resolve_target_callable` / `_flow_generic_fluid` and pass 7's
  unresolvable-target refusal in `_flow_recursive`. (`tests/test_duplicate_names.py`)
- `register_class` names a class by its OWN `__dict__` mark (and `get_class(cls)` reads the same);
  `key_for(cls)` is computed live. Registration refuses what it cannot name or bind
  (`ConfigurableDefinitionError`); `@staticmethod` goes above `@configurable`. Enumeration iterates
  `list(...)` snapshots — no lock. `load_configurables` collects per-entry errors, is never called
  at import, and catches `Exception`, never `BaseException`. (`tests/test_registry.py`,
  `tests/test_load_configurables.py`)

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

**What you may change.** Not the discriminator. It is the full tag tuple because the two real
collision shapes differ on *different* axes — picking either one as "the" disambiguator solves
half the problem and looks finished.

Not the `AmbiguousClassError` / `UnknownClassError` sibling relationship, for the reason above.

The persistence trade-off in the third consequence was revisited and **decided: `dump()` keeps
emitting the public key.** The obvious alternative — always emit the dotted key, so a written
config is immune to a future namesake — was implemented and measured, and it does not buy
durability. It trades one failure for a more common one:

| what changed after the config was written | bare name | dotted key |
|---|---|---|
| an unrelated package registers a namesake, tags differ | `AmbiguousClassError` (loud, at load) | resolves |
| ...namesake with identical tags | resolves to the namesake — but the clobber **warns at registration** | resolves |
| **the class moves module** (an ordinary refactor) | resolves, the class is still registered | `UnknownClassError` |

Both spellings are handles into a live registry, not import paths — neither survives an
environment that has not registered the class. The only axis they differ on is *which* change
breaks them, and a class changing module is far more routine than an unrelated package claiming
its name. The dotted form also loses the one case with no diagnostic anywhere: a class defined in
a script keys as `__main__.Name`, which is meaningless to any other process.

Always-dotted additionally costs readability in every dumped document and breaks the explicit pin
that a unique name round-trips as itself. Reopen this only with evidence that namesake collisions
outnumber refactors in practice — the measurement above, not intuition, is what should move it.

---

## 5. Deferral withholds construction, not configuration

*2026-08-03*

**Context.** Some dependencies cannot be built when the config is read, because an argument they
need does not exist yet. The canonical one is an optimizer: it takes the model's parameters, and
the model is built by the same pass that would build the optimizer. A config engine that
instantiates everything it finds cannot express that object at all — it either constructs it
without the argument (wrong, and the failure lands far away, at first use) or forces the
dependency out of the config entirely, taking every knob beside it (`lr`, `weight_decay`) with it.

So there has to be a way to say "this one is built later, by its owner". That is `!lazy:` in YAML
and `Partial[T]` / `PartialClass(...)` in Python.

The subtlety, and the thing that was wrong for a long time, is what "later" is allowed to defer.
Deferring construction is the point. Deferring *configuration* looks like the same thing and is
not: a marker's kwargs are a plain mapping, so merging a key into them **builds nothing**. The
two statements are independent, and conflating them made a slot that a consumer declared in
code — `self.optimizer = PartialClass(AdamW, lr=1e-4)` — unreachable from configuration entirely.
Every spelling failed, and the run trained at the hard-coded rate and reported nothing.

**Decision.** Deferral withholds **construction only**. A deferred marker is broadcast into,
addressed, tuned and ordered exactly like an eager one; the single thing withheld is the terminal
build.

Three rules follow, and they are load-bearing together:

1. **Nothing auto-builds a `PartialClass`.** Not the recursive descent of a materialization pass, not the
   post-init attribute step, not an external deep-flow walker. A bare `Target` (`!class:`) in the same
   position *is* built eagerly — that difference is the whole distinction between the two markers,
   and it is why a slot needing a runtime argument must be `!lazy:` and not `!class:`.
2. **An explicit `flow()` builds it, deliberately.** `flow()` means "build this now", so the
   owner calls it when it has the missing piece. The Partial-ness defers *automatic* construction,
   never a direct request.
3. **It is configured like anything else.** Broadcast keys merge into its kwargs; a mapping
   addressed at its slot tunes it rather than replacing it; a kwarg set in code is a default and
   loses to a later document key, exactly as a constructor default does. (Before the tuning
   half, the mapping *replaced* the slot: `optimizer: {lr: 0.5}` left a plain `dict` where an
   optimizer belonged, and the kwargs set in code — `weight_decay` — vanished with it.)

**Consequences.**

- The knobs beside the runtime argument stay in configuration. That is the whole return: `lr`
  is tunable from YAML and from a CLI override even though the object cannot be built yet.
- A slot's declaration is a promise about *timing*, not about reachability. A reader seeing
  `PartialClass(...)` in an `__init__` body knows it is built later, not that it is beyond config.
- Discovery has ONE authority (2026-07-29): `partial_param_names` reports a slot deferred by
  EITHER signal — a `PartialClass(...)` value or a `Partial[T]` annotation, constructor parameter and
  `__init__`-body attribute alike. It originally scanned the signature only, which made the
  annotation load-bearing on params and decorative in the body: a consumer whose deferred slots
  all lived in the body reported an *empty* set while annotating every one of them, and stayed
  correct only because those slots happened to hold `PartialClass` values.
- `solidify()` must be idempotent, because an owner may flow the same slot more than once.
- The cost: the object does not exist until someone flows it, so an error in its construction
  surfaces at that call rather than at load. That is inherent — the argument genuinely is not
  available earlier — and it is why the deferred target should still be cheap to build once its
  input arrives.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **Exactly two construction modes.** `partial` alone decides whether a marker is built — not the
  parent, the depth or the position. `!class:Foo` == `!class:Foo()`; `!partial:`/`!lazy:`/
  `_partial_: true` is the only deferral. Never a third mode or a context-dependent build rule
  (pass 7 already reaches a built node before pass 8 builds it).
- A slot the receiving class declared deferred (`Partial[T]`, or a body slot holding
  `PartialClass(...)`) stays unbuilt whatever the value says — read via `partial_param_names` in
  `_flow_target` and on the post-init path. The one promotion site is `_apply_post_init_attrs`;
  the promoted marker keeps `_yaml_loc` and merge bookkeeping; it logs at DEBUG (user ruling
  2026-08-22). (`tests/test_partial.py::test_class_into_lazy_default_slot_is_deferred_SILENTLY`)
- **A `PartialClass` is never auto-flowed** (not by `load()`, not by external walkers), but it IS
  broadcast into like a `Target`; never re-add an `isinstance(v, PartialClass)` early return in
  `_resolve_kwarg_value`. An explicit `flow(node)` builds it; a mapping at its slot tunes it; a
  kwarg set in code is a default. (`tests/test_partial.py`, `tests/test_deferred_broadcasting.py`) §5.
- **Naming:** `PartialClass` (the marker class), `Partial[T]` (the annotation), `partial_param_names`,
  `_partial_` — never give the class and the alias one name; discriminate by `marker.partial`.
  Subscript the alias with the interface (`Partial[Optimizer]`). `introspect._PARTIAL_CALL_NAMES`
  matches the call name in SOURCE — add a new spelling there.
  (`tests/test_partial.py::test_one_marker_type_two_modes`,
  `::test_the_body_slot_scan_matches_the_canonical_call_names_only`)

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

The third and fourth lines are the record in miniature: the same marker is fully configured and
still unbuildable, and only the caller that holds `params` can finish it.

**What you may change.** Not rule 1, and specifically not by re-adding an early return for
`PartialClass` in the kwarg-resolution path. That is the shape the original bug had: it read as "leave
deferred values alone", which is right about building and wrong about configuring, and the
result was that an identical marker behaved differently depending on whether it was written in a
document or created in code. If a future change needs a value left entirely untouched, that is a
*different* marker with a different name — do not overload this one.

Rule 2's asymmetry with rule 1 is deliberate and worth keeping explicit: automatic walkers skip a
`PartialClass`, a direct `flow()` does not. Making `flow()` also skip it would leave no way to build the
object at all.

---

## 6. Position is settled once, and the marker remembers

*2026-08-03 (recorded 2026-08-08)*

**Context.** Confluid has one precedence rule — document order, last spec wins — and the ordered
merge that applies it runs once per marker, when `_prepare_kwargs` walks the surrounding context
and unrolls the marker's own kwargs at its slot's position. But a later pass exists: the
nested-marker broadcast in `engine._resolve_kwarg_value`, which fills markers that never met the
document (a constructor default `Target(Engine, power=7)`, a body slot `PartialClass(AdamW, lr=1e-4)`).
Left alone, that pass re-applies a bare key over a contest the ordered merge already settled —
which is a specificity tier by another name, the exact thing the one rule forbids.

Something must therefore say "this marker's kwargs are already ordered". The first discriminator
was `_yaml_loc`: a marker carrying a source location was "authored", one without was "a code
default". That answered wrong for one shape — a document that *tunes* a code-built marker
(`optimizer: {lr: 0.5}`) merges into the code marker and inherits its **empty** location, so the
author's value read as a default and lost to any bare key regardless of where either sat.

**Decision.** An explicit engine flag, `Fluid._order_resolved`, stamped by `_flow_recursive` the
moment the ordered merge has run for that marker; the broadcast pass skips any key the marker
already carries once the flag is set. `_yaml_loc` is demoted to diagnostics — an error-message
pointer, never a precedence input.

Two corollaries carry the same idea to the places the flag cannot reach:

- A **mapping addressed at a deferred slot** is applied post-construction and a plain dict
  carries no position — so the contest is decided *where the ordering is still visible* and only
  its outcome travels (`Fluid._late_bare_keys`: per dict-valued slot, the bare keys positioned
  later than it).
- On the **configure() path** the verdict is call-scoped — a `beaten` parameter computed by the
  owner's scan — never marker state. It was briefly stamped on the marker, and a second
  `configure()` carrying only a bare key found that key still marked "lost" against a document
  it never saw and silently kept the first call's value (measured: 77 -> 50).

**Consequences.**

- Engine bookkeeping lives on the marker (`_order_resolved`, `_late_bare_keys`,
  `_addressed_keys`), because the marker is the only thing that survives between the passes that
  write and read them. Every read goes through the `fluid.is_order_resolved` /
  `late_bare_keys_of` / `addressed_keys_of` accessors, so each default is written down once.
- The guard is load-bearing and measured: disabling it fails 7 tests, including a
  document-authored marker losing to an *earlier* bare key.
- The CANDIDATE set both verdicts draw from — which keys can cascade, and where each sits — is
  single-sourced in `broadcast._cascade_scalar_positions` since the D7 ruling (2026-08-10,
  record 8): bare keys at their own index, a `'**'` rider's scalar contents at the rider's
  index. The two corollaries above keep their opposite directional reads (keys AFTER the slot
  on the load path, keys BEFORE the block on the configure path) — that is the per-caller
  ordering model; the candidate set is not allowed to differ again.

- **Composition must produce the order the author reads** (2026-08-11). Everything above governs
  arbitration *within* one document; `include:` is what produces that document, and it was
  producing an order the files do not show. Two defects, one cause — the composition step did not
  obey the rule the rest of the system does:

  1. **The directive's position was discarded.** `include:` was popped and the WHOLE including file
     merged over the result, so writing it first or last made no difference: the including file
     always won. A config therefore could not express "these are my fallbacks, let the shared file
     win" at all.
  2. **An overridden key kept the INCLUDED file's position.** `merger.deep_merge` assigned overlay
     values into a copy of the base, and Python keeps a key's original position on assignment — so
     an override written after an `include:` lost to an addressed block inside that include, while
     the identical document written flat gave the opposite answer, with no diagnostic on either
     path.

  The decision is that **an `include:` behaves as if the included document were pasted into the
  source document at that line** — the same "splice at the wrapper's slot" rule `!scope:` blocks
  already follow, since both are constructs that contribute keys. `loader._splice_includes` cuts
  the document at the directive's slot, pastes the included documents there, and folds the segments
  with `deep_merge`, which now re-anchors an overridden key at the overlay's position so a key
  written on both sides survives once, at the later position, with the later value. Fix (2) is the
  same repair `expand_dotted_mapping` received on 2026-08-09 for dotted heads (anchor where the
  spelling was WRITTEN, never append), applied to the other producer of key order; fix (1) is what
  makes the directive's own position mean something.

  **Consequences, measured** (every config in the reference workspace using `include:`, 14
  loadable, directive on lines 2–70 — mid-file placement is normal, so this is not a change that
  only bites exotic files): key ORDER changes in all 14; no VALUE changes in any. Order is
  precedence here, so that is not "nothing" — those configs are one edit away from a different
  outcome — but the change bites only where a key is set on **both** sides of the directive, and
  none of them does that. With `include:` on line 1 the segment fold reduces to exactly what the
  old merge produced, which is why the common spelling is unaffected by construction rather than
  by luck.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **Producers produce the author's reading order:** `loader._splice_includes` pastes an include at
  the directive's line; `deep_merge` re-anchors a restated key at the overlay's position;
  `merger.expand_dotted_mapping` anchors a fresh head where it was written and applies every key
  in ONE pass in document order, both branches symmetric. A later marker REPLACES an earlier dotted
  head (PA24, user ruling 2026-08-20). (the position group in `tests/test_merger.py`, incl.
  `::test_the_two_orderings_DISAGREE`; `tests/test_document_order.py::test_a_later_marker_replaces_an_earlier_dotted_head`)
- **A dotted line on a marker's kwarg keeps the LINE's position, per key (BC4, user ruling
  2026-08-19, option B — never move the whole marker).** `expand_dotted_mapping(stamp_positions=True)`
  (top level only) stamps it, `fluid.dotted_positions_of` reads it, `_dotted_protected` gates by the
  delivering top-level key, and `dump()` re-emits it as a dotted line (`_reemit_dotted_positions`).
  (the BC4 group in `tests/test_document_order.py`;
  `tests/test_hydraide.py::test_a_dotted_kwarg_position_survives_the_emit_round_trip`)
- **A block-delivered mapping is arbitrated at the BLOCK's position.** At a slot holding a marker,
  `_MergeSink.dict_at_slot` stamps every kwarg the block writes, at every depth
  (`_stamp_block_positions`, the BC4 stamp). At a slot holding no marker, the sink records
  `beaten_per_slot` and pass 7's `_view_for` narrows that slot only (children see the un-narrowed
  view). `_late_bare_keys_per_slot` still serves a marker's own dict kwargs and the post-init tune;
  deleting either half is wrong. (the C2 and BC1 groups in `tests/test_cross_path_pins.py`)
- The candidate set is the one `broadcast._cascade_scalar_positions`; the directional reads stay
  per caller. A verdict is call-scoped, never marker state.
  (`tests/test_document_order.py::test_a_second_configure_is_not_bound_by_the_first_ones_verdict`)
- The engine fields on `Fluid` are read through `fluid.addressed_keys_of` / `is_order_resolved` /
  `late_bare_keys_of`, never a bare `getattr`.

**Example.**

```yaml
lr: 0.9                                  # earlier bare key ...
opt: !lazy:torch.optim.AdamW(lr=0.5)     # ... loses to the later own kwarg -> 0.5
```

Swap the two lines and the bare key wins instead. Without the flag, the broadcast pass would
apply `lr: 0.9` in **both** orderings. The composition corollary, across two files — the same two
files, in the two include positions:

```yaml
# base.yaml       # main.yaml, include FIRST     # main.yaml, include LAST
lr: 0.1           include: base.yaml             lr: 0.3
Stage:            lr: 0.3                        s: !class:Stage()
  lr: 0.2         s: !class:Stage()              include: base.yaml
                  # -> s.lr = 0.3                # -> s.lr = 0.2
```

**What you may change.** Not the discriminator: `_yaml_loc` must never again gate precedence
(diagnostics drift toward absence — a merged, tuned, or hand-built marker legitimately has no
location, and absence must not mean "default"). And never persist a configure()-path verdict on
the marker — it would outlive the document that produced it. Nor may any future merge helper
reinstate base-anchored positions: if a mechanism produces a document, its key order is a
precedence decision, and it must be the author's reading order.

---

## 7. Interpolation burns in — at load, for every spelling

*2026-08-08*

**Context.** `${...}` interpolation ran at load time for plain mapping and list values, but the
Resolver returned any Fluid whole — so a placeholder written inside a `!class:`/`!lazy:` tag's
mapping body stayed the literal string on every path, silently, while the quoted-string spelling
of the same target (`"!class:Src(input_dir=${DATA_ROOT})"`) interpolated, because the
string parser resolves per kwarg. Two spellings of one target, two answers — and the losing one
was the spelling the docs recommended.

**Decision.** The load-time Resolver pass walks a marker's kwargs too
(`Resolver._interpolate_fluid_kwargs`) — **text-only** and **in place** — and the substituted
value **burns in**.

Three alternatives were rejected, each for a stated reason:

- *Flow-time (late-bound) substitution* — it would break the single-pass contract, make a value
  depend on *when* a deferred slot is built (an environment change between load and
  `configure_optimizers` changes the run), and duplicate a channel that exists: `!ref:` to a
  plain key is the late-binding mechanism, and stays it.
- *A full `load(until="settled")` walk of the kwargs* — that would also parse `"!ref:"`/`"!class:"` strings
  and eagerly resolve `Reference` fluids, changing when deferred values bind. Only text
  substitution happens; strings keep their prefixes for flow-time parsing, matching the
  top-level order (interpolate first, parse later).
- *Copy-on-write kwargs* — marker identity is load-bearing (the flow memo and `!ref:` sharing
  key on `id()`), and a naive copy of a marker reached twice would split the one-marker-one-
  instance guarantee. In-place follows the precedent `_expand_block_keys` set for marker kwargs.

**Consequences.** `dump()` emits the substituted value, so a reload in a different environment
reproduces this run — reproducibility over freshness, by design. A deferred `!lazy:` slot flowed
later sees the load-time value. A hand-built marker passed through `load()` gets its
kwargs rewritten in place; a template reused across environments would keep the first
environment's values (accepted as exotic; see below).

**Held in the code.** The rules a change keeps, each with the test that pins it:

- `${...}` dispatches on name shape: an identifier is an environment variable, a dotted/bracketed
  name a config path. Bare `$IDENT` is env-only, read after the `${...}` pass, on author text only
  (substituted text is never re-scanned). Bare `{key.path}` is deliberately not supported.
- **`$$` is a literal `$` in the final objects:** pass 6 never expands or rewrites it; the collapse
  happens once, at the document→objects boundary (`engine.collapse_escapes` in `instantiate`, and
  in `configure()` after the settle); `dump()` escapes `$` → `$$`. Never collapse in the resolver;
  never add a dump parameter.
- **Interpolation is pass 6, after expansion, single-pass, and burns in.** Do not reorder the
  passes and do not add a second interpolation pass. A late-bound slot uses `!ref:`.
  (`tests/test_resolver.py`, `tests/test_load_stages.py`,
  `tests/test_loader.py::test_config_key_interpolation_end_to_end`)

**Example.**

```yaml
run: {name: exp42}
opt: !lazy:Sink()
  out_dir: "${DATA_ROOT}/${run.name}"    # substitutes at load; construction stays deferred
```

`dump()` of the loaded marker emits `/store/exp42` — changing `DATA_ROOT` and reloading the dump
reproduces the original run.

*Addendum 2026-08-20 — `$$` is the literal-`$` escape (CD10).* Burn-in made a dumped `$NAME`
re-interpolate on reload, breaking the round-trip rule. `dump()` now emits every `$` as `$$` and
loading collapses `$$` back to `$` — values and mapping keys alike, uniform because a
representer cannot tell keys from values; where the collapse happens is the 2026-08-22 addendum
below. One spelling, borrowed from the compose convention, no new resolution semantics.

**What you may change.** Not to a full `load(until="settled")` of kwargs (it changes when deferred values
bind), and not to flow-time substitution (it re-opens the two-answers problem as a
*when*-you-flow dependence). A memoized-copy variant — one copy per marker per pass, preserving
aliasing — is an acceptable refinement if in-place mutation of hand-built templates ever bites
in practice.

*Addendum 2026-08-22 — the escape collapses once, where the document becomes objects.* The
first placement collapsed `$$` during interpolation, which made the document stage
non-idempotent: `load(load(x, until="document"))` re-expanded a `$NAME` the first call had just
un-escaped. And the key half lived in the plain-dict branch only, so a dict inside a marker's
kwargs kept its `$$`. Pass 6 now leaves `$$` exactly as written (each side of a `$$` split
interpolates on its own and the parts are re-joined with `$$`), and the collapse happens ONCE,
at the boundary where the document becomes objects: `engine.collapse_escapes` in `instantiate`
(keys and values, any depth, marker kwargs included) and in `configure()` after its settle.
`hydraide.emit` collapses the settled tree before `dump()`, which escapes every `$` again, so
the emitted file carries `$$`. The resolver never collapses, and `dump()` takes no parameter
for it.

```python
doc = 'cmd: "echo $$HOME"\n'
load(doc, until="document")                       # {'cmd': 'echo $$HOME'}  — and again on its own output
load(doc)                                         # {'cmd': 'echo $HOME'}
dump(load('j: !class:Job {cmd: "echo $$HOME"}\n')["j"])   # cmd: echo $$HOME
```

---

## 8. One scanner — the walk exists once

*2026-08-08; one driver since 2026-08-17 (record 19)*

**Context.** Record 3 unified the precedence rule's *vocabulary* — one module for the scope tags,
the tagged view, and the accept-lists. It deliberately stopped there, and within a week the audit
found what stopping there costs: the marker path and the live-object path still wrote their own
*sentences*. The block-consumption ladder existed twice with a byte-identical comment on its third
branch, and five NEW cross-path differences had accumulated (a routing-hoist merge condition, a
list value tuning deferred slots on one path only, the Fluid self-broadcast guard missing on one
path, and two grammar differences nobody had ever decided). Nothing but memory distinguished the
deliberate ones from the drift.

**Decision.** The walk itself exists once. ``_scan_view`` owns the main loop, the five-branch
``_consume`` ladder, own-kwargs consumption, and position bookkeeping; it emits every gate
outcome to a sink in document order (last emission per key wins — which IS the precedence rule).
What a walk may ask about the node consuming the view is confined to two declared seams:

- a **receiver** (``_Receiver``), built ONLY by ``_receiver_for_target`` — every gate the walk
  consults is a named predicate on it (``accepts_value`` / ``dict_slot`` / ``own_dict_routes`` /
  ``skip_bare_value``), so a new rule is a new predicate, not a branch in the walk;
- a **sink** (``_MergeSink``) — an effect writer only. **A sink may not grow branches on keys or
  scopes**; a new rule belongs in the scanner behind a receiver predicate, or nowhere.

Since record 19 there is one driver: ``configure()`` turns its live objects into a marker
document and runs the same pass 7, so the live-object receiver and sink this record once paired
with the marker ones are gone, and "cross-path" is no longer a dimension — ``tests/test_*_parity.py``
and ``tests/test_cross_path_pins.py`` remain as BEHAVIOUR pins of the one path.

The rewrite was proven equal, not assumed: a verbatim copy of the old implementation was replayed
against every real invocation captured over an 18-document corpus (values, key order, scope
tags), then DELETED — a retained reference would be a second copy of the rule. Dispatch is a
visitor, not a decision-object stream: a 2,500-marker pass emits tens of thousands of decisions,
and method calls replace closure calls one-for-one.

**Consequences.**

- A divergence in the WALK is unrepresentable — there is one walk. A divergence in a *predicate*
  is one function in one diff.
- **D5 (ruled 2026-08-09): rider content aimed at a declared deferred slot reaches it, whichever
  value shape** — a glob-delivered mapping (``'**.optimizer.lr': 0.01``) and a glob-delivered
  scalar (``'**.lr': 0.01``) both tune the slot, gated by the NoBroadcast opt-outs like every
  cascade form (the receiver's ``dict_slot`` predicate admits a gated dict at a DECLARED key).
  Pinned as a spelling matrix in ``tests/test_cross_path_pins.py``.
- Receivers are cached per pass (a receiver is a pure function of spelling × target × instance
  name), so 2,500 same-class markers build about one.
- **D6 (ruled 2026-08-10): a function-OBJECT target is introspected as itself, everywhere.** The
  "normalize `marker.target` into the thing to introspect" idiom existed six ways, and five
  degraded a plain callable to `None` (`resolve_class` is string/type-only) — so a code-built
  `PartialClass(builder_fn, …)` slot ran the cascade with NO NoBroadcast gates while the public
  `accepts_broadcast` said the key was refused. Every site now goes through the one
  `broadcast._settability_target`. Pins: the D6 pair in ``tests/test_cross_path_pins.py``.
- **D7 (ruled 2026-08-10): a `'**'` rider is a bare delivery and orders by ITS document
  position.** The rider × slot-addressed-mapping contest was position-INSENSITIVE (the late-keys
  verdict kept BARE top-level keys only; rider contents sit under the dict-valued `'**'` entry and
  were invisible, so the mapping always won). The verdict reads ONE candidate set,
  ``broadcast._cascade_scalar_positions`` — bare keys at their own index, a rider's scalar
  contents at the rider's index (record 6). Pins: the rider matrix in
  ``tests/test_document_order.py``.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **The walk is `broadcast._scan_view`.** A sink never branches on keys or scopes; a new rule is a
  `_Receiver` predicate in `_receiver_for_target`, with a pin. `_View` carries per-key `_KeyScope`
  tags — `copy()`/`update()` keep them, `dict(view)`/`{**view}` flatten them (root document only).
  (`tests/test_scanner.py`)
- Glob keys (`*`, `**`) are routing metadata — they never reach ctor kwargs, setattrs,
  `__confluid_kwargs__` or settled marker kwargs. (Scoping grammar: `docs/broadcasting.md`.)

**Example.**

```python
# the ONE walk, one composition
def _prepare_kwargs(cls_name, own_kwargs, parent_context, target=None, self_obj=None, self_key=None):
    receiver = _receiver_for_target(cls_name, own_kwargs, target)
    sink = _MergeSink(receiver.cls_name, target=target or cls_name, self_obj=self_obj)
    _scan_view(parent_context, receiver, sink, own_kwargs=own_kwargs, self_obj=self_obj, self_key=self_key)
    return sink.merged
```

**What you may change.** Not the sink rule: the moment a sink branches on a key name or a scope,
the rule has two homes again and this record's history restarts. A new gate is a new receiver
predicate with a pin. The child-view splice (``_splice_kwargs_at_slot``) stays a thin composition
over the shared primitives ``_merge_rider`` / ``_merge_routing`` / ``_spent_at_boundary`` — never a
mode-flagged function.

---

## 10. Unexercised surface is kept until 1.0 — the census ruling

*2026-08-10*

**Context.** A consumer sweep (16 workspace projects; `.py`, `.ipynb`, `.yaml`) found a set of
published, documented, pinned features with zero live users. Each dead-surface audit re-greps
them, re-flags them, and someone re-litigates; one already earned an individual keep-ruling
(the bake machinery — a mandate note) written precisely so "the next audit stops at the why".
This record generalizes that move to the whole census.

**Decision.** The unexercised surface is KEPT, classified three ways, and reviewed as a set at
the 1.0 boundary — where "pre-1.0 minors may break" expires and keep-or-prune becomes a
compatibility commitment either way.

| Tier | Members | Why kept |
|---|---|---|
| **Escape hatches** — value is existence, not usage | `!notscope:`, `NoBroadcast[T]`, `broadcast=False`, `capture=False` | the design's default posture (cascade-on, capture-on, positive scopes) is safe only while the opt-out exists; `!notscope:` additionally defines the declared-value check's third exemption (record 1) |
| **Awaiting their consumer** | `@axis=value` / `$key` selectors, `eager=` | built for recurring situations (a real registry collision in a config; the next plain-constructor class); the first real user activates them |
| **Review at 1.0** | `${dotted.key}` config-path interpolation, `strict_typing=` | no escape-hatch or consumer-in-waiting argument on file; if still unused when 1.0 approaches, these are the prune candidates |

**Consequences.** An audit that greps a census member and finds zero users STOPS HERE — a new
finding requires new evidence (a defect, a drift, a maintenance cost that materialized), not a
re-run of the same grep. New zero-user surface does not join the census silently: it needs its
own entry with a tier and a reason, added when it ships.

**Example.** The shape of a census hit in an audit report:
`!notscope:` — zero configs → census tier "escape hatch" (record 10) → no finding.

**What you may change.** The tier of a member, with evidence (a shipping user moves a member out
entirely). The 1.0 trigger date, never the existence of a trigger — an undated "someday" is how
the census would rot back into per-audit re-litigation.

---

## 11. Two spellings, one IR — the plain-YAML format

*2026-08-11*

**Context.** Confluid's object graph rode custom YAML tags (`!class:` / `!lazy:` / `!ref:` /
`!scope:`). Tags are compact and they carry a source location for free, but they make
the document unreadable to anything that is not confluid: `yaml.safe_load` on `!class:MLP` raises
`ConstructorError: could not determine a constructor for the tag`. Every external consumer — `yq`
in a CI script, a schema-aware editor, a diff viewer, a config linter — is locked out, and so is
anyone arriving from a config system whose files are plain YAML.

The tag grammar had also grown a trap of its own. Because YAML ends a tag at whitespace,
`!class:Model(a=1, b=2)` parses to a target literally named `Model(a=1,` with **both kwargs
silently dropped** — no error at load, a failure much later and nowhere near the typo.

**Decision.** Accept a second spelling that is ordinary YAML, using reserved mapping keys:
`_target_` / `_partial_` for construction, `_ref_` for references, `_scope_` / `_notscope_` for
conditional blocks. `_target_` and `_partial_` deliberately reuse
the wider ecosystem's vocabulary rather than inventing a private one.

Both spellings produce **the same Fluid markers**. The reserved-key path is a parse-time
conversion and nothing else: includes, scopes, interpolation, broadcasting, flow, `configure()`
and `dump()` are untouched and cannot tell which spelling produced a marker. That is what lets the
two coexist inside a single file.

The conversion is registered on the **default mapping tag**, and its reserved-key test reads the
YAML *node's* key names — constructing no values to answer it. A mapping carrying none of the
reserved keys delegates straight to PyYAML's own constructor, so the ordinary path keeps its
performance and its alias/recursion behaviour exactly. Markers built this way are stamped with
their node's source location, so the new spelling loses none of the tag form's diagnostics.

"Key names" means the names the node *carries*, not the ones it spells literally: the read sees
through merge keys (`<<:`). Reading literal keys was the original implementation and it made
`derived: {<<: *base}` — the standard many-variants-of-one-node idiom, and core YAML 1.1 — load as
an inert dict holding a literal `_target_`. The conversion below the gate was never at fault: it
resolves the merge already, which is why one unrelated literal reserved key on the same node made
the anchor's `_target_` work. Widening the read keeps the "construct no values" property that the
fast path depends on, because a merge key can be followed through the *node* graph.

**Consequences.**

- A confluid config can be plain YAML. That is the whole point, and it is testable in one line:
  `yaml.safe_load(doc)`.
- Both spellings are first-class input (record 19): the tag form is the preferred AUTHORING
  form, the reserved-key form is what `hydraide` EMITS. Parity is pinned per construct
  (`tests/test_plain_format.py::test_both_spellings_agree`) so a divergence is a test failure
  rather than a surprise in a run.
- A malformed marker now raises a located `ConfigurationError` — the opposite of the silent
  kwarg-dropping the tag grammar allowed.
- YAML's own reuse machinery applies to markers, so anchors and `<<:` compose with `_target_`
  without a confluid-specific spelling. Anything that widens the opt-in test has to preserve two
  properties: it constructs no values, and it identifies a merge key by PyYAML's merge *tag* — a
  quoted `"<<"` is an ordinary string key and must stay data.
- `${ref:…}` / `${env:…}` join `${...}` as resolver-style placeholders. They are
  checked before the dotted-name test, because `oc.env` contains a dot and would otherwise route
  to config-key lookup.
- A reference must be a whole value. `"pre-${ref:x}-post"` raises rather than stringifying an
  object into a plausible-looking value.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- The Fluid family is the only in-memory marker form; there is no dict marker. Code synthesizing
  a marker builds `Target(name)` and then `.kwargs.update(...)`.
- Tag constructors are registered once on `loader.ConfluidLoader`, never on the global
  `yaml.SafeLoader` (that would hand markers to every library's `safe_load`); `resolver.parse_value`
  stays on plain `yaml.safe_load`. (`tests/test_loader.py::test_global_safe_loader_stays_clean`)
- Both spellings MUST produce the same markers; a behaviour reachable from one spelling only is a
  bug in that spelling. The one asymmetry: `_scope_` takes a mapping, so it can carry several
  dimensions. (`tests/test_plain_format.py::test_both_spellings_agree`,
  `::test_the_two_spellings_can_be_mixed_in_one_document`)
- The reserved-key path is a parse-time conversion only: `loader._reserved_to_marker` is the one
  site; no reserved-key branches in `scopes`/`broadcast`/`engine`/`configurator`/`dumper`. It rides
  the default mapping tag and decides from the NODE's key names (`loader._node_key_names`, which
  sees through `<<:` by the merge TAG, handles `<<: [*a, *b]` and chains, and keeps
  `seen: Dict[int, node]` against self-merges); a mapping with no reserved key goes to PyYAML's
  own constructor. Never simplify `_node_key_names` back to a comprehension. (the merge-key group in
  `tests/test_plain_format.py`)
- A malformed marker raises a located `ConfigurationError`, never degrades — in both spellings
  (`_refuse_degrading_tag_shapes`, `_parse_inline_kwargs`, `_refuse_reserved_keys_in_tag_body`).
  A directory or a non-UTF-8 file at a config path is a located error too, never a raw
  `IsADirectoryError`/`UnicodeDecodeError`. (the malformed-marker group in
  `tests/test_plain_format.py`; `tests/test_loader.py::test_a_directory_is_refused_as_not_a_config_file`;
  `tests/test_cli.py::test_hydraide_prints_one_line_for_an_undecodable_file_and_for_an_engine_defect`)
- `_partial_` pairs with `_target_` only; the check sits in `_reserved_to_marker` right after the
  discriminator is chosen, before the per-discriminator branches. Never move it into a branch. It
  is parse-time (an inactive scope block still raises). (the P10 group in `tests/test_plain_format.py`)
- **A string is never parsed as a marker (user instruction 2026-08-18).** A value starting with a
  marker prefix (`resolver._STRING_MARKERS_ALL`, exact prefixes, never a bare `!`) is refused,
  naming the unquoted tag and the reserved-key form; `flow()` of a string passes it through. It
  carries no `file:line` because a scalar has none. Never re-add a string parser.
  (`tests/test_loader.py::test_a_marker_written_as_a_quoted_STRING_is_refused`,
  `::test_an_ordinary_value_starting_with_a_bang_is_untouched`,
  `tests/test_resolver.py::test_a_marker_written_as_a_string_is_refused_at_every_depth`)
- **Tags are the authoring form, reserved keys the machine form, and neither warns (user ruling
  2026-08-15).** No tag warning, no tag→plain migration tool, no spelling scan of examples in
  either direction. `!lazy:` stays an alias. (`tests/test_plain_format.py::test_neither_spelling_warns`)
- **The one codemod is `confluid.spelling.to_tags` (plain → tags).** It edits LINES (comments
  survive); what it cannot convert is reported as a `Finding`, never guessed; `convert_file`
  writes only when `hydraide.emit(before) == hydraide.emit(after)` under every declared scope
  activation. Generated documents (a `dump()`, a run's `final.yaml`) are never converted. (`tests/test_spelling.py`)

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

**What you may change.** Which keys are reserved, while they stay namespaced in the `_x_` form
that no real parameter name occupies. Not the invariant that both spellings converge on one IR —
a behaviour reachable from only one spelling is a bug in that spelling, not a feature.

---

## 12. One slot enumeration, six projections

*2026-08-12*

**Context.** Six readers ask "which slots does this target have": the broadcast accept-list (may
a key land here at all), `engine._ctor_params` (constructor argument vs post-init setattr),
`broadcast.declares_key` (does the target NAME this key), `schema.input_specs` (the I/O contract
a GUI renders), `schema.get_hierarchy` (the dotted paths a CLI builds flags from), and
`to_pydantic` (the validating model every AI surface reads).

Each walked the signature itself and hand-rolled its own "minus `self`/`cls`" filter, with a
different set of parameter-kind exclusions. Measured on one class, they gave **five different
answers**:

| reader | answer |
|---|---|
| accept-list | `['head', 'loaders', 'lr', 'pos_only']` |
| `_ctor_params` | `['lr']` |
| `input_specs` | `['pos_only', 'lr']` |
| `get_hierarchy` | `['loaders', 'lr', 'pos_only']` |
| `to_pydantic` | `['head', 'lr', 'pos_only']` |

Three were defects rather than differences. `loaders` is a `*args` name — it can never be passed
by keyword, so a config key of that name reaches nothing; the accept-list admitted it (landing it
as a post-init attribute nothing reads) and `get_hierarchy` published it as a CLI flag Python
rejects at the call. And `declares_key` — the public predicate consumers are told to call
*instead of* re-deriving settability — gave **opposite** answers for the same parameter kind
depending on whether the class also took `**kwargs`, because it short-circuited to the accept-list
in one case and ran its own kind-filtered walk in the other.

None of this raised. It produced a form with a missing field, a flag that does nothing, a schema
that omits a knob.

**Decision.** One enumeration, `introspect.slots(target) -> tuple[Slot, ...]`, returning rich
records (`name`, `kind`, `annotation`, `default`, `source`) in signature order. Each reader keeps
its difference as a **projection over kinds** rather than a private walk.

This is the shape the earlier rejection of a shared helper demanded rather than forbade. That
`NOTE` recorded three objections — the dumper needs ORDERED params, the accept-list needs its
`**kwargs` → `None` sentinel, schema needs rich `inspect.Parameter` metadata — and every one is
about the RETURN TYPE of a *name-set* helper. None is about the enumeration underneath, which was
the same walk five times.

**Consequences.**

- **Five answers became three, one per question actually asked**: what is configurable at all
  (accept-list, `to_pydantic`), what the signature declares (`input_specs`, `get_hierarchy`),
  what the constructor can take (`_ctor_params`). A reader may still differ — but only on purpose.
- **`var_positional` is no longer a slot anywhere.** This is a behaviour change: a bare key
  matching a `*args` name previously landed as a post-init attribute and now does not.
  `positional_only` is deliberately KEPT settable, because it falls through to a post-init
  `setattr`, which is what `configure()` has always done for it — so both paths agree.
- **The packaged-mode warning moved to the accept-list.** It used to fire from inside the body
  scan; the scan now lives in `introspect`, which is stdlib-only and has no logger. The
  accept-list is where the consequence lands anyway (an unscannable `__init__` means post-init
  slots are absent from *that* set), and every path that broadcasts into a class consults it.
- **`slots()` reports a name ONCE**, letting the signature claim it. `body_slot_names()` is the
  sibling projection over the same walk for the different question "what does the body assign" —
  `self.model = model` is both a parameter and a body assignment, and the accept-list unions them.
- **The last three private walks were retired on 2026-08-13** — the consolidation had left
  `to_pydantic`'s *signature* half, `broadcast._get_param_kinds` and the dumper's two walks
  un-migrated, and each carried a wrong answer the shared enumeration already had right:
  `to_pydantic` filtered by NAME (`_SKIP_PARAMS`), so an ordinary parameter literally named
  `args` vanished from the model and `extra="forbid"` refused the legal call; `_get_param_kinds`
  was blind to body slots, so `self.transforms: list[Any]` took an addressed list under
  `configure()` and refused it under `load()`; the dumper kept variadic names every other reader
  drops. All three now project by kind set (`_FIELD_KINDS` / `_DUMP_KINDS`), and the agreement
  table pins `to_pydantic`'s field set so a private walk cannot reappear unnoticed
  (`tests/test_introspection_agreement.py::test_a_param_literally_named_args_or_kwargs_is_a_slot_for_EVERY_reader`).
  One consequent rule: `_classify_annotation` peels `Annotated` first, because `slots()` resolves
  hints WITH extras — without the peel every range-marked container param would have flipped
  from its container kind to `None`.
- **The cache is declared in `introspect` and registered from `broadcast`**, the reverse of the
  `engine._parent_blacklist_cache` arrangement, for the same reason: `introspect` imports only the
  stdlib and must keep doing so, while `broadcast` owns the one per-pass clear.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **One slot enumeration:** `introspect.slots(target)` → `Slot(name, kind, annotation, default,
  source, owner)`. A reader states its rule as a KIND SET (`slot_names(target, {...})`), never a
  re-derived filter; `body_slot_names` answers "what does the body assign". Only a kind excludes a
  slot, never a name (projections `pydantic_export._FIELD_KINDS`, `dumper._DUMP_KINDS`).
  (`tests/test_introspection_agreement.py`, incl.
  `::test_a_param_literally_named_args_or_kwargs_is_a_slot_for_EVERY_reader`) §12.
- `var_positional` is not a slot anywhere; `positional_only` is settable (post-init setattr) on
  purpose; `var_keyword` makes the accept-list `None` (accept everything) and is never a declared
  name.
- A class with no `__init__` anywhere declares nothing (`slots()` skips `object.__init__`).
  `scan_init_body` unpacks tuple/list/starred targets; `for self.i …` and `with … as self.x` stay
  invisible ON PURPOSE (a counter or a resource is not a setting). (the I1/I3 groups in
  `tests/test_introspect.py`)
- The class-attribute scan: a public class attribute is a slot whatever its value (`None`, an
  assigned callable). Invisible: a method defined in the class body, a
  `functools.cached_property`, a `__slots__` descriptor (the body scan claims that name). A body
  slot assigned a literal carries it as `Slot.default`. (the N-tail group in
  `tests/test_introspect.py`; `tests/test_strict_attrs.py::test_strict_accepts_a_none_valued_and_an_assigned_callable_class_attr`;
  `tests/test_dumper.py::test_a_slots_class_round_trips_its_body_slot`;
  `tests/test_all_gaps.py::test_get_hierarchy_reports_a_literal_body_slot_default`)
- **Owner scope:** declared-options listings (`get_hierarchy`, `to_pydantic`, `dump()`) keep only
  body slots whose `Slot.owner` is `@configurable`; the accept-list keeps the whole MRO (the engine
  subtracts via `_get_parent_attr_blacklist`). A new body-slot reader chooses this filter
  explicitly, as an `owner` filter, never a second walk. A body slot's annotation is resolved once,
  in the enumeration. (`tests/test_pydantic_export.py::test_a_non_configurable_bases_body_slots_never_become_schema_fields`,
  `::test_slot_owner_names_the_declaring_class`, `::test_body_slot_ANNOTATIONS_reach_the_generated_model`)
- `broadcast._get_param_kinds` classifies `slots()` annotations (an annotated body slot takes a
  dict/list like a ctor param, on both paths); `_classify_annotation` peels `Annotated` first.
  (`tests/test_broadcast_robustness.py::test_param_kinds_reports_an_annotated_body_slot`,
  `tests/test_parity.py::test_an_addressed_list_at_an_annotated_body_slot_lands_on_the_LOAD_path`)
- **`introspect.init_callable(target)`** answers "whose signature governs the call" — a class's
  `__init__`, any other callable itself. Never read `target.__init__` (a function resolves to
  `object.__init__`, which accepts everything). (`tests/test_callable_target.py`)

**Example.**

```python
from confluid.introspect import slot_names, slots

for slot in slots(Trainer):
    print(slot.name, slot.kind, slot.source)
# lr       keyword     signature
# loaders  var_positional signature      <- named, but addresses nothing
# head     body_slot   body_scan

# each reader states its rule as a kind set, not a re-derived filter
slot_names(Trainer, frozenset({"keyword", "var_keyword"}))   # what the ctor can take
```

**The annotation half** *(2026-08-12, same day)*. The first cut unified the NAME enumeration and
left the TYPE one duplicated: `Slot.annotation` was `Any` for every body slot, while
`pydantic_export` and `confluid.partial` each ran their own AST scan to resolve
`self.run_name: Optional[str]`. Nothing checked the two agreed, across **163 annotated body slots**
in production code. `slots()` now resolves them once — measured at 74 µs for a class with ten
annotated slots, cached once per distinct class per pass, against a 278 ms materialize; lazy
resolution was considered and rejected for that ratio, since it would have made `Slot` something
other than a plain NamedTuple.

That exposed the one thing a name set genuinely cannot express, and it is why `Slot` carries
`owner`: the two readers want **different MRO scopes**, not different filters.

| reader | scope | why |
|---|---|---|
| accept-list | whole MRO | a bare key may legitimately set a framework base's `self.training`; the engine subtracts those later (`_get_parent_attr_blacklist`) |
| `to_pydantic` | `@configurable` owners only | otherwise every model in a torch/Lightning tree grows `training` / `prepare_data_per_node` fields no config should set |
| `get_hierarchy` | `@configurable` owners only | same reason, measured the hard way: shipped without the filter, it put twelve `keras.Model` internals into a CLI's `--docs` as options (522 of 859 body slots workspace-wide are owned by a foreign base) |

Measured before the change: projecting naively would have added exactly
`['allow_zero_length_dataloader', 'prepare_data_per_node', 'training']` to every generated schema.
So the walk is shared and the SCOPE is the reader's, expressed as a filter on `owner` rather than
as a second walk.

**What you may change.** Which kinds a given reader projects, and which owners — those are the
knobs, and each choice is pinned with its reason in `tests/test_introspection_agreement.py` and
`tests/test_pydantic_export.py`. Not the invariant that they all read ONE enumeration: five private
walks is what produced five answers, and the pins exist so the next change to a projection is a
visible diff rather than a sixth answer.

## 13. The opt-out is structural, not a marker

*2026-08-13*

**Context.** confluid had two ways for a class to say "this is not a config knob". One was
structural — a setter-less `@property` is derived state, so every reader skipped it. The other was
a marker: `@ignore_config` stamped `__confluid_ignore__`, and seven separate call sites checked it
(the accept-list, `engine._apply_post_init_attrs`, both `schema` hierarchy walkers, both
`pydantic_export` field builders, `introspect._non_signature_slots`).

Two mechanisms answering one question is the shape record 12 exists to prevent, and it had already
drifted the same way. `introspect._non_signature_slots` skipped a marked class attribute *without
claiming its name*, so the body-slot loop immediately behind it re-admitted the same name as a
`body_slot`. The result was the accept-list disagreeing with the engine:

| | answer |
|---|---|
| `accepts_key(cls, "scratch")` | `True` — the predicate consumers are told to trust |
| the engine | discards the value (it checks the marker; the accept-list does not) |
| warning | none |
| `report.failed` | empty |

A config line was thrown away in silence, and the public settability predicate said it would land —
the same failure record 12 fixed for `declares_key` and `*args`, one layer over.

Measured before deciding: of **275 registered classes across the workspace, 0 used the marker.** Its
only occurrence anywhere was a documentation example applying it to a read-only `@property` — where
it was a **no-op**, because the structural rule already excluded that property. The same class with
and without the decorator answered identically on all four surfaces (`accepts_key`, `get_hierarchy`,
`to_pydantic`, the accept-list).

**Decision.** The marker is deleted, with no deprecation shim. The structural rules are the opt-out:
a read-only `@property` for derived state, a leading underscore for private state.

A shim was rejected because it would have to keep working, and "working" here means preserving a
predicate that lies. Pre-1.0, a `**Breaking**` changelog entry and a loud `ImportError` cost a
consumer one line; a silent shim costs them a discarded config value.

**Consequences.**

- **A public name is gone** (`from confluid import ignore_config` raises). Nothing in the workspace
  imported it, so the break is entirely external.
- **Seven marker checks disappear**, and every reader in record 12 loses a rule. The remaining
  exclusions are *properties of the declaration itself*, which is why they cannot drift apart:
  there is no stamp for one reader to honour and another to miss.
- **A class attribute shadowing a body slot now behaves as written** — the key that was silently
  discarded lands. This is the behaviour change; no class in the workspace has that shape.
- **`to_pydantic` loses its only way to suppress a declared constructor parameter.** A declared
  parameter is now always a field, which is what a model *of the constructor* should say: a
  read-only property of the same name shadows the instance attribute after construction, not the
  argument. Body slots are still filtered by the property rule.

**Example.**

```python
@configurable
class Cache:
    def __init__(self) -> None:
        self.scratch = None          # a body slot — an ordinary knob

    @property
    def size(self) -> int:           # read-only: derived, never a knob, no marker needed
        return len(self._entries)
```

```yaml
cache:
  _target_: Cache
  scratch: /tmp/mine   # before: silently discarded when `scratch` carried the marker
                       # after:  obj.scratch == "/tmp/mine"
  size: 99             # warned about, and the property keeps computing its own value
```

**What you may change.** Which structural properties exclude a slot — that a setter-less property is
derived state, that a leading underscore is private — are rules a reader projects, and each is pinned
in `tests/test_introspection_agreement.py`. What must not come back is an exclusion **marker whose
answer the accept-list and the engine can disagree about**. If a "settable via config but hidden from
display" need ever arrives, it has to be honoured by the display enumerators *and* the accept-list in
the same change, or it rebuilds exactly the divergence removed here.

---

## 15. A mapping at a slot means ONE thing, decided by what the slot holds

*2026-08-13*

**Context.** `engine: {power: 50}` addressed at a slot had FOUR different outcomes depending on
which path resolved it and what sat in the slot — and two of them silently destroyed the child.
The configure path carried a three-way dispatch (marker → tune, live configurable → recurse, else
→ assign); the load path carried only two arms (marker → tune, else → assign the raw dict), so a
live child — the simplest class shape, `self.engine = Engine(-1)` — was replaced by the override
dictionary itself, and a nested `_target_:` recipe at a constructor-param slot was clobbered by a
class-block override the same way (C1/C1b, 2026-08-13 — both measured; the same document
answered `dict {'power': 50}` through `load()` and `Engine 50` through `configure()`).

**Decision.** One classifier, `broadcast.dict_at_slot_kind(existing)`, answers for every site:
``"marker"`` → tune (`tune_marker`); ``"configurable"`` → walk into the live child
(`engine._apply_mapping_onto_live` on the load path, the recursion `configure()` always had on
the live path); ``"assign"`` (plain data or nothing) → the mapping IS the value; ``"opaque"``
(any other live object, an unresolved `Reference` included) → a located
`ConfigurationError` — the user ruling of 2026-08-13 is REFUSE, never silently replace an object
with a dictionary. `_MergeSink.dict_at_slot` applies the marker arm pre-construction, so a
class-block override tunes a nested recipe instead of deleting it. The classifier reads
`vars()`-sourced values and the CLASS mark only — no property getter runs.

**Consequences.** The simplest class shape (`self.engine = Engine(-1)` + a YAML override) now
works as read, on both paths identically. The one new refusal fires only where the mapping could
never have meant anything (an object confluid cannot reach into); everything the assign arm
covered before — dict-typed slots, absent slots, routing sub-blocks — is byte-identical. The
load path gained a small dedicated walk for the recurse arm; folding it and `configure()`'s
`_assign` into one application engine is recorded follow-up work, not this change.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- Both code spellings of a marker slot (body slot; ctor default via `engine._ctor_default_markers`)
  tune through `engine._tune_slot_marker`. A runtime kwarg is a call argument, never a tune; a full
  marker at the slot replaces the default. Never a third copy. (the ENG-1 group in
  `tests/test_dict_at_slot.py`) §15.
- A ctor-DEFAULT marker builds one child per host (`_broadcast_onto_instance` copies it); sharing is
  `!ref:`.
- **Dict-at-slot has ONE dispatch, `broadcast.dict_at_slot_kind`, on every path:** marker → tune;
  live `@configurable` → walk into it; plain data or nothing → assign; any other live object → a
  located refusal (user ruling 2026-08-13: never silently replace an object with a dict). The
  classifier reads `__dict__` values and the class mark only. Never a per-path arm.
  (`tests/test_dict_at_slot.py`) §15.
- **Composition tunes a marker:** in `merger.deep_merge` an overlay mapping over a `Target` tunes
  it (a `Reference` base is replaced); a marker over a marker of the same target and kind merges
  kwargs (`merger._same_marker_target`), a different target or kind replaces, a selector never
  tunes. It recurses itself — never `tune_marker` (single-level, and `broadcast` imports
  `merger`) — and COPIES, never mutates (base markers are shared). (the marker-merge group in
  `tests/test_merger.py`, incl. `::test_the_merge_does_not_mutate_the_BASE_marker`)

**Example.**

```python
@configurable
class Host:
    def __init__(self):
        self.engine = Engine(power=-1)          # a live child — no marker

load("h: {_target_: Host, engine: {power: 50}}")["h"].engine.power   # 50 (was: the slot became {'power': 50})
```

*Addendum 2026-08-20 — the assign arm on an EMPTY slot is a documented divergence (CD21).* A
child built in the constructor's own body exists only after construction, so `load()` classifies
the slot "assign" (nothing there yet) while `configure()` sees the live child and tunes it. The
divergence is documented in the configure guide rather than fixed: the alternative — building the
mapping as the slot's ANNOTATED class — is annotation-driven promotion, which this record
deliberately rejected; and the class shape that triggers it already violates the
no-work-in-constructors rule.

**What you may change.** The per-kind effects may be tuned — but only through the ONE classifier
and with both paths' pins updated together (`tests/test_dict_at_slot.py`). What must not come
back is a per-path dispatch: two arms on one path and three on the other is exactly how the
silent destruction shipped.

*Addendum 2026-09-26 — a constructor DEFAULT is what a slot holds too.* The marker arm fired for
a body slot (`self.optimizer = PartialClass(...)`) but not for the same marker written as a
constructor default (`optimizer: Partial[Adam] = PartialClass(Adam, …)`), because pass 7 never
sees a default (it is not in the document) and the constructor filter handed the mapping to the
constructor as data — the optimizer became `{'lr': 0.1}` (review 2026-08-22 ENG-1). Both code
spellings now go through ONE engine site, `engine._tune_slot_marker` (tune a copy, then apply the
bare keys the document ordered after the slot), called post-init for a body slot and before the
constructor call for a default (`engine._ctor_default_markers`).

```yaml
trainer: !class:Trainer          # def __init__(self, optimizer: Partial[Adam] = PartialClass(Adam, lr=1e-3, weight_decay=0.01))
  optimizer: {lr: 0.1}           # -> PartialClass(Adam, {'lr': 0.1, 'weight_decay': 0.01})
```

---

## 16. An id()-keyed store pins what it keys on — by construction

*2026-08-13*

**Context.** The memo mandate ("every marker a memo keys on MUST be pinned") existed and was
enforced at the sites the original incident touched — and nowhere else. Four other id()-keyed
stores had no pin, and each was measured serving a wrong answer to a recycled address:
`configure()`'s visited `Set[int]` skipped 450 of 512 reachable objects under DEFAULT gc (the
walk's flow temporaries died mid-call); the public-`flow()` instance-memo write handed one
object another's dependency; the slot-tune memo write collapsed 12 tuned slots onto 5 shared
instances; the slots cache served a freed unhashable callable's slots to the next object at its
address. A fifth defect rode the same path: the ordering stamp written to whatever the tune
returned — sometimes the BUILT instance, an `AttributeError` on `__slots__` targets.

**Decision.** The rule generalizes from "the engine memos" to EVERY id()-keyed store, and where
possible the pin is structural rather than a discipline: `configure()`'s visited store is a
`Dict[int, Any]` whose value is the object (recording an id IS pinning); the slots cache's value
is `(target, slots)` (the entry pins its own key); the two remaining memo writes append to
`_EngineState.memo_keepalive` like their siblings. The ordering stamp is guarded to markers.

**Consequences.** Pinned objects live until their pass/call ends — bounded by pass size, and
correctness requires exactly that lifetime. No behavioural change beyond the bugs disappearing;
every pin's test was proven red against the pre-fix code in the same change.

*Addendum 2026-08-19.* The pass-7 `flow_memo` write was the one id()-keyed store this record
missed: its keys were document-owned markers (alive for the whole pass) until the pass-7
dict-at-slot tune started feeding it short-lived `tune_marker` copies one day before the record
was written. Same symptom (one node handed another node's settled child), same fix (append to
`memo_keepalive`), same proof (red-then-green in `tests/test_memo_pinning.py`). The lesson the
record already states, sharpened: the pin belongs at the STORE's write, not at the producer of
whatever happens to be keyed today — a new producer of temporaries must not be able to re-open
the bug.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **Every id()-keyed store pins the object it keys on**: the engine memos append to
  `_EngineState.memo_keepalive` at every write site (pass-7 `flow_memo` included);
  `configure()`'s visited store is `Dict[int, Any]` holding the object; `introspect._slots_cache`
  stores `(target, slots)`; the `_order_resolved` stamp goes on markers only. A new id-keyed store
  ships with its pin. (`tests/test_memo_pinning.py`,
  `tests/test_ref_identity.py::test_sibling_list_items_do_not_share_an_instance_via_recycled_ids`) §16.

**Example.**

```python
# configurator.py — the structural form of the rule:
visited: Dict[int, Any] = {}
visited[id(obj)] = obj        # the value IS the pin; a Set[int] was the bug
```

**What you may change.** A new id()-keyed store may choose either form (structural value-pin or
keepalive append) — but it ships WITH its pin and a test in `tests/test_memo_pinning.py`, or it
does not merge. Never "optimize" a pin away because the object "should" be alive: the four bugs
above were each that assumption.

---

## 17. Includes and scopes settle by alternating, not by one ordering

*2026-08-15*

**Context.** `include:` splicing and scope resolution are separate passes, and the order between
them is a genuine dilemma rather than an arbitrary choice.

Splicing **first** — the original order — means a scope block's own `include:` is still unspliced
when the block is activated. The block's contents land in the parent as an ordinary `include:`
key with nobody left to process it, so the directive leaked into the loaded config as literal
data. The same value-wise walk left a marker's include as a constructor kwarg named `include`.

Splicing **second**, or simply adding the missing splice call to the ScopeBlock branch, fixes
those but breaks something else: the file of an *inactive* block gets opened. A framework-specific
overlay would become mandatory in every checkout, including ones that never activate that
framework — a config that loads today would start raising `ConfigFileNotFoundError` on a colleague's
machine.

Neither single ordering is correct, because the two passes each produce input for the other.

**Decision.** Alternate them until they settle. `loader._settle_scopes_and_includes` runs
`resolve_scopes` then `_process_includes_recursive`, repeating while a pass splices anything, and
raising after `_MAX_SETTLE_PASSES`. A marker's kwargs are exempt from the deferral and splice in
the normal pass: a marker is unconditional — always part of the document — so there is no file to
avoid opening.

The alternation must repeat rather than run twice: an activated block can splice a file that
carries its own scope block whose activation exposes a further include. The cap exists because
that recursion has no natural fixpoint in one pathological shape — two files including each other
from inside scope blocks expose one another's directive forever, and the per-splice `_included`
set is copied per branch, so it cannot see across passes.

**Consequences.** Every load pays one extra document walk (the settling pass that finds nothing):
measured at 0.11 ms against a 9–23 ms load of a 27 KB config. A conditional include is genuinely
conditional — the file is not read, not merely discarded. A pathological include cycle across
scope blocks reports a sentence naming the entry file instead of hanging.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **`include:` works in every position, and scopes and includes settle by alternating**
  (`loader._settle_scopes_and_includes`, capped by `_MAX_SETTLE_PASSES`): a marker's include splices
  in the normal pass; a scope block's include is deferred until the block activates and is never
  opened otherwise; it is anchored to its block's file (`loader._anchor_deferred_include` — probes,
  never opens). (the P15 and PA1 groups in `tests/test_includes.py`) §17.
- **The splice is the include paste:** `scopes._splice_key` goes through `merger.deep_merge` per key
  (a mapping over a marker tunes it, a nested block merges, a restated key re-anchors). Never
  `out[k] = v`. Two active `include:` values combine into a list. (the splice group in
  `tests/test_scopes.py`)

**Example.**

```yaml
lr: 0.1

torch_only:
  _scope_: { framework: torch }
  include: torch_overrides.yaml   # spliced when activated; NOT OPENED otherwise
```

```python
load("main.yaml")                                  # {'lr': 0.1} — the file need not exist
load("main.yaml", scopes=["framework=torch"])      # torch_overrides.yaml spliced at the block's slot
```

**What you may change.** The cap, and which node kinds defer their include. What must not come
back is a single fixed ordering: whichever one you pick, it is wrong for the other half of the
problem. If a future preprocessor resolves interpolation into include paths, it joins this
alternation rather than preceding it — an include path that depends on a config key is circular,
and only values from outside the document (environment, CLI, scope activation) can resolve before
the document exists.



*Addendum 2026-08-19 — the splice is the paste.* Alternation settled WHEN a block's contents
land; it said nothing about HOW, and the splice was a plain `out[k] = v` while the paste it claims
to mirror is `deep_merge`. So the two disagreed on every collision: a block re-stating a marker
slot with a mapping deleted the marker, a nested block lost its other keys, and a spliced key kept
the earlier writer's position (an activation flipped which later line won). `scopes._splice_key`
now applies `deep_merge` per colliding key (the common fresh-key case copies nothing), with one
special case — two `include:` values combine into a list so both files are read — and
`deep_merge` merges two same-condition `ScopeBlock`s under one key. One rule, one module,
two callers; the third site the P1 record counted (composition) has a fourth (splicing).

```python
# scopes._splice_key — the whole rule
merged = deep_merge({key: existing}, {key: value})[key]   # tune / deep-merge / replace
out.pop(key); out[key] = merged                           # re-anchor at the later writer
```

*Addendum 2026-09-26 — a deferred include remembers its file.* Deferring a block's own
`include:` past activation also deferred WHERE it is looked up: by then the document no longer
knew the block's file, so the settle resolved it against the entry file — and, through the
two-step door every CLI uses (`load(x, until="raw")` → `load(raw, scopes=…)`), against the
caller's working directory, reading a same-named file there silently (review 2026-08-22 PA1; an
included file's block, review 2026-08-19 PA1). The decision keeps the deferral and adds one step
while the block's file is being read: `loader._anchor_deferred_include` rewrites each entry the
search tiers FIND to the path found. It probes, never opens — an inactive overlay still need not
exist — and a total miss keeps the entry as written, so the not-found message is unchanged.
Rejected: carrying the origin on the block through `resolve_scopes` (the splice drops it) or a
path-carrying `str` subclass (the dumper cannot represent it).

```python
raw = load("configs/train.yaml", until="raw")        # torch_settings: !scope:framework=torch {include: torch.yaml}
load(raw, until="document", scopes=["framework=torch"])   # reads configs/torch.yaml, never ./torch.yaml
```

---

## 18. Clone is removed — independence is a second marker

*2026-08-15*

**Context.** `Clone` (`_clone_:` / `${clone:}` / `!clone:`) was the deep-copy reference: a marker
that resolves like a `Reference` but yields an independent instance, with overrides applied by the
referent's kind. The census that kept it as an "escape hatch" (record 10) and a 2026-08-15
re-census both found zero users: one comment in `confluid.example.yaml`, a `RESERVED_KEYS` list in
two downstream test files, nothing else.

**Decision.** Remove it, in every spelling, and make the removal LOUD. Independence has one
spelling — write the marker again — and sharing has one — `_ref_` / `${ref:}`. This is a ruling
on unchanged facts, not new evidence, and record 10's "escape hatch" tier no longer lists it.

The loudness is the part that costs code: `_clone_` stays in `RESERVED_KEYS` so the loader refuses
it with a location instead of loading it as data; `clone` stays in the marker-resolver set so
`${clone:x}` raises instead of surviving as a string.

**Consequences.** ~150 lines gone (a marker class, a tag constructor, a resolver arm, two engine
helpers with their four-arm override semantic, a dumper branch, 21 tests). One
fewer marker kind for every walker, the dumper, the classifier and any preprocessor to model. A
0.2.0 user of `!clone:` gets a located error naming the replacement. YAML anchors + a second
marker cover the copy case in plain YAML, which is also what a preprocessor would emit.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **Kwargs on a reference tune the shared referent (user ruling 2026-08-19, option A):**
  `resolver.fold_reference_kwargs` runs once in `loader._load`, after expansion, before
  interpolation; the kwargs compete at the REFERENT's position. Never tune at pass 7. (the
  reference-kwargs group in `tests/test_ref_identity.py`) §18.

**Example.**

```yaml
proto: {_target_: Box, size: 3}
a: ${ref:proto}                  # SHARED — a is proto
c: {_target_: Box, size: 3}      # INDEPENDENT — a second marker, a second instance
d: {_clone_: proto}              # -> ConfigurationError, located, naming both spellings above
```

**What you may change.** The wording of the refusal. Not the loudness — a removed spelling that
degrades to data is the failure mode the reserved-key format exists to end.

*Addendum 2026-08-19 — kwargs on a reference tune the shared object.* Two spellings parsed
kwargs onto a `Reference` (`{_ref_: proto, k: 5}`; `!ref:proto` with a body — the tag constructor
discarded it) and a third put them there at expansion (`a.optimizer.lr: 9.0` through a reference);
nothing read them, so all three vanished with an empty report. The ruling (user, 2026-08-19,
"option A" over refusing) keeps the reference what this record made it — ONE object, no copy —
and gives the kwargs the only meaning consistent with that: they tune the referent, for every
alias. The mechanism is `resolver.fold_reference_kwargs`, run by `load()` once — after expansion,
before interpolation: the kwargs move into the referent marker's OWN kwargs, exactly what `proto.k: 5` does, so
they take the referent's position under the one precedence rule (a later bare key still wins)
instead of becoming a late tune that beats everything. A reference to a plain value cannot carry
kwargs and is refused with its location.

```yaml
proto: !class:Box {size: 3}
a: !ref:proto
  color: red          # == proto.color: red — proto, a (and any other alias) are ONE Box
```

---

## 19. hydraide — one preprocessor emits a resolved plain document; the runtime consumes it

*2026-08-15 (rulings); landed 2026-08-17*

**Context.** A `load()` runs nine passes and applies the ONE precedence rule to a document, and
`configure()` used to re-derive the same rule over live objects. Two implementations of one rule
is where the 2026-08-13 report's largest family came from (C1/C1b/P1/P7/C2 — each a site where the
copies disagreed), and every ordering question that month was answered by measuring engine
behaviour, because nothing wrote the resolved document down. Meanwhile the format had converged on
Hydra's vocabulary (`_target_` / `_partial_`) without being consumable by anything Hydra-shaped,
and two census-kept features (Clone, attribute references) each carried a runtime branch for a
spelling that a preprocessor makes unnecessary.

**Decision.** `hydraide` is passes 1–7 — parse (either spelling), import, include, scope,
expand, interpolate, broadcast — followed by a serializer: `confluid.hydraide.emit(source,
scopes=…)` is `dump(load(source, until="settled"), anchor_names=…)` and `check(path)` is "the
file is its own resolution" (a unified diff otherwise). It emits ONE plain-YAML document in which
every marker carries its FINAL kwargs, every contest is settled, shared markers are named YAML
anchors (`&preprocess_0`), deferral is `_partial_: true`, and no `_ref_` survives — a reference
to a marker is the anchor, a reference to a plain value is inlined, a miss is a located error.
The command line is `confluid/cli.py` (Click, the `confluid[cli]` extra): `hydraide emit | check |
completion`, with `--scope` completing from what the document declares. The runtime consumes that
document: `load()` ends in pass 7 (`engine._flow_recursive` — the same pass `emit` serializes) and
pass 8 (`engine.instantiate` — every `Target` at any depth built from its settled kwargs; anchors
share one instance via the id-memo; `_partial_` defers). `configure()` reuses the rule by way of
the document — `dumper.to_markers(objects)` → merge the config after it → `load(until="settled")`
→ `_apply` writes the settled values back — so the rule exists once and no path re-derives it.

Four rulings, each with the measured fact it rests on:

1. **Attribute references are removed** (`${ref:obj.attr}` / `!ref:obj.method()` — ~13 sites
   in the workspace, one shape: two streams reading `.train` / `.val` of one built split). They
   have no plain-YAML or Hydra form. The FIRST segment of a dotted reference decides what it is: a
   document key walks STRUCTURE only (dict keys, list indices — `!ref:cfg.lr`,
   `!ref:packs[1].name`); anything else is an import path (`!ref:posixpath.join`, what `dump()`
   emits for a function-valued param — KEPT, because the Hydra-native `_target_` on a function
   CALLS it and a third construction mode is forbidden). A structural walk that leaves structure
   is REFUSED by `resolver.refuse_attribute_reference` with the node's `file:line:col` and the
   rewrite, on `load()` and `emit` alike. The one workspace shape rewrote with no engine change:
   the referent's class already had a selector parameter (`split=`), so each view is a marker of
   its own, the recipe anchored and `<<:`-merged, every view `!ref:`-ing the same source.
   Measured before 2026-08-11, when `load(until="settled")` still built the referent of an attribute reference:
   3.9 s on a real config whose split scans 37 archives, against a steady-state cost of about 10 ms.
2. **Tags are the PREFERRED AUTHORING form; plain is the MACHINE form; both are first-class
   input and neither warns.** The two-spellings-one-IR invariant (record 11) gains a third
   witness — hydraide's output is byte-identical whichever spelling produced the document.
   `!partial:` is the tag for a deferred marker (the name of the key it emits); `!lazy:` is an
   alias. Confluid's guides and examples show tag INPUT beside plain OUTPUT, and
   `confluid.spelling.to_tags` / `convert_file` is the line-based plain → tag codemod for a file a
   human wants to edit again (it writes only when `emit(before) == emit(after)` under every scope
   activation the document declares; what the grammar cannot convert is REPORTED, never guessed).
3. **`configure()` is dump → resolve → apply.** F2 (body slots dumped) is what made `dump()`
   faithful enough to be the graph's document. Bare-key broadcasting on live objects keeps
   working; the second walker (`_walk` / `_LiveSink` / `_tune_deferred` / `_assign`) and its
   broadcast-side helpers are gone, because there is no second path left to keep in parity. A
   NAMED object is addressable by a dotted attribute path (`configure(trainer=t,
   config={"trainer.model.lr": 0.7})`); a chain of INSTANCE names past the first level
   (`a.b.c.value`) is not a spelling (the load path never had it). Cost: `configure` on the
   2,500-marker benchmark runs the full pass 7 (188 ms vs 163 ms before).
   Recorded 2026-08-17 on the same benchmark: while construction descended one level only, `load` built none of
   the 2,500 markers under plain mappings and `configure` walked a tree of unbuilt markers in 12.7 ms.
4. **Clone is gone** (record 18); a second marker is the one independence spelling, which is
   exactly what the emitted document contains.

**Consequences.** "What did my config resolve to?" is `emit(cfg)` — a file, not an experiment;
`load(emit(x)) == load(x)` is the pinned contract and the emitted document is CLOSED (no
reference in it) and OmegaConf-parseable (anchors, `_target_`, `_partial_` — pinned with
`omegaconf` as a test-only dependency; parseability, not instantiation, is the contract).
Construction no longer re-runs the cascade into a marker's own kwargs (`_flow_target` feeds the
resolver the marker's own glob blocks only), so the benchmark that builds its 2,500 markers runs
at the wall time the non-building one did. **Two things the design expected to leave the engine
did NOT, and the reason is measured, not chosen:** a marker created INSIDE a constructor — a body
slot `self.optimizer = PartialClass(Adam)`, a ctor default — is invisible to pass 7 (the AST scan
knows the slot's NAME, not the marker it will hold), yet the workspace's trainers rely on a
top-level `lr: 0.3` reaching it; so `_broadcast_onto_instance` and the post-init dict-at-slot
tune stay, fed from the document's top-level keys — the one delivery the emitted document cannot
show, and `load(emit(x))` still reproduces it because those keys are in the document. And the
flat-view scanner (`broadcast.py`) IS pass 7, so it never leaves. A reference is scoped
nearest-enclosing-scope-then-root, not root-only: an included FRAGMENT's internal `!ref:` must
find the fragment's key; a scope never answers with the reference itself (F6). Costs:
dump-fidelity limits become `configure()` limits (an opaque subtree cannot be re-resolved); an
anchor does NOT follow an include-overlay tune — the tune COPIES the marker at the key (P1) and
every alias site keeps the original, so `&m`/`*m` is not an authoring replacement for `${ref:m}`
under includes (pinned in `tests/test_hydraide.py`). Running `configure()` through the document
exposed four pass-7 defects, all fixed IN pass 7 so `load()` got them too: a same-named child slot
lost its slot (F7), `tune_marker` was single-level (F8), a marker nested in a LIST kwarg had no
slot (F10), an instance-name block equal to the marker's attribute key displaced the marker (F11)
— the mechanism for F10/F11 is the slot KEY threaded through pass 7 (`_flow_recursive(slot_key=)`
→ `_prepare_kwargs(self_key=)` → `_scan_view`), and the C2 verdict is applied inside pass 7
(`_view_for(slot)` pops the beaten bare keys for the descent into a block-delivered slot), which
is what makes the settled document the answer `configure()` can apply.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- `hydraide` is the one emitter of the plain form and a WRAPPER over passes 1–7:
  `dump(load(source, until="settled"))` plus named anchors and the re-emitted `import:`
  (`loader._IMPORT_ACCUMULATOR`). It adds no pass and re-derives no rule — a wrong emitted
  document is a defect in pass 7 or `dump()`, never in `hydraide.py`. It refuses exactly what
  `load()` refuses.
- The command is Click, imported by `confluid.cli` only (guarded `ImportError` naming the extra);
  the engine never imports Click. Contract: a located `ConfluidError` → one stderr line, exit 1;
  usage error → exit 2; stale `check` → exit 1 with the diff on stdout; any other exception → one
  `internal error while resolving …` line, exit 1. A relative CONFIG resolves through the search
  tiers first. `--scope` completion reads `discover_dimension_values(load(config, until="raw"))`,
  falling back to `COMP_WORDS` when Click aborts before binding CONFIG — never derive the config
  elsewhere. (`tests/test_cli.py`)
- `load(emit(x)) == load(x)` and `emit(emit(x)) == emit(x)`; output is byte-identical for both
  spellings. Identity is per marker, not per container; an anchor does NOT follow an
  include-overlay tune. (`tests/test_hydraide.py`)
- **Pass 7 settles, pass 8 builds.** `instantiate` builds every `Target` from its settled kwargs
  and never re-runs the cascade into a marker's own kwargs. The context's bare keys are read at
  construction only for markers born inside a constructor (`_broadcast_onto_instance`, the
  post-init tune). Never add a third reader of the context at construction.
  (`tests/test_instantiate.py`) §19.
- **A reference is settled once, in pass 7** (`engine._settle_reference`): nearest enclosing scope,
  then the root; never itself; a marker is shared, a plain value inlined; a miss is a located
  `ReferenceResolutionError` at `"settled"` and `"objects"` alike. CLI overrides go
  `load(until="document")` → merge → `load(document)`.
  (`tests/test_list_index_refs.py::test_e2e_drone_labels_index_pattern`)
- `configure()` = `dumper.to_markers(objects)` → merge the config → `load(until="settled")` →
  `_apply`. There is NO second walker; do not add one. A class attribute is not walked into, a
  marker attribute is tuned in place, the ctor-kwargs capture is only a dump fallback.
  (`tests/test_configure_via_document.py`, the C3/C4 groups in `tests/test_configurator.py`)
- It finalizes AFTER applying, post-order. (`tests/test_configurator.py::test_configure_applies_values_before_solidify_fires`,
  `::test_configure_does_not_rebuild_an_already_solidified_object`)
- `dumpable_kwargs` and `_apply` read a slot the same way: a property-shadowed slot never runs its
  getter and the captured kwarg is its value; every other slot is read with `getattr` (so an
  `nn.Module` submodule or a `__slots__` slot is found and configured in place).
- A key that NAMES an object is written as dotted lines at its own line
  (`configurator._overlay_as_dotted_lines`; a shape the dotted grammar cannot carry keeps the
  in-place fold) and recorded by `_record_named_overlay` — one applied record per accepted key.
  Never record in `_set`. `_apply` runs `_warn_undeclared` before every set. `scopes=` threads
  into the inner load.
- **A marker at a slot holding a live child of the SAME class tunes the child (user ruling
  2026-08-18)**; a different class is built; do not generalize to subclasses or containers
  without a measured case. (`tests/test_configure_live_child.py`)
- `configure()` skips a settled kwarg equal to the capture when the attribute does not exist (the
  capture is the dump fallback, not a config change).
- **Attribute references are removed (user ruling 1b, 2026-08-17).** The FIRST segment decides: a
  document key walks structure only; anything else is an import path (`!ref:posixpath.join`). A
  walk that leaves structure is refused by `resolver.refuse_attribute_reference` (in
  `_flow_recursive` and `_flow_reference`) with the location and the rewrite; the `${a.b}`
  placeholder refuses entering a marker the same way (`resolver._path_enters_marker`). Nothing is
  constructed for a `Reference`. Do not extend the walker into a marker's kwargs. Pinned con
  cases: a purely structural resolution is inlined by pass 7, and a document key literally named
  `a.b` wins over the walk. (`tests/test_attribute_refs_removed.py`, `tests/test_list_index_refs.py`)

**Example.**

```yaml
# base.yaml — either spelling; the tag one shown        # experiment.yaml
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

**What you may change.** The serializer's cosmetics (anchor names, key order within a node). Not
the invariants: hydraide's output for the two spellings of one document is byte-identical; a
construct hydraide cannot express in plain YAML is REPORTED, never emitted as data; and the
runtime never re-derives precedence — if a runtime path needs the rule, it goes through the
document.

*Addendum 2026-09-26 — a block's position is kept per KEY, and so is a named override's.* Two
pass-7 mechanisms carried a position per SLOT and were one level deep. (1) The C2 verdict popped
the bare keys a class block out-positioned from the whole view of the slot it tuned: a grandchild
the block reached (`Trainer: {sched: {opt: {lr: 0.5}}}`) got its value at its own earlier
position and lost to an earlier bare `lr`, while the middle node the block never set lost that
bare key altogether (review 2026-08-22 BC1). A block tuning a marker now stamps every kwarg it
writes, at every depth, with the top-level keys written before it
(`broadcast._stamp_block_positions`) — the stamp a top-level dotted line already carries (BC4),
read by the same `_dotted_protected` gate and re-emitted by `dump()` the same way; the per-slot
narrowing stays only for a slot that holds no marker. (2) `configure()` folded a key naming an
object into that object's marker, which sits at the front of the merged document, so every bare
key beat it (CD1). The override is now written as dotted lines at its own line
(`configurator._overlay_as_dotted_lines`), the spelling pass 5 already orders per key; a shape the
dotted grammar cannot carry (a marker leaf, a glob key) keeps the fold.

```yaml
lr: 0.01
Trainer: {sched: {opt: {lr: 0.5}}}   # emit() -> ... lr: 0.01 / trainer.sched.opt.lr: 0.5 — replays identically
```

---

## 20. `load()` is the ONE door — every stop point is a stage, not a name

*2026-08-17.*

**Context.** The document pipeline has four places a caller may want to stop (see [The
Lifecycle](lifecycle.md) → "Where you can stop"): after the raw read (scope discovery must see the
`_scope_` blocks before pass 4 splices them away), after the Fluid IR (a CLI merges its overrides
here, BEFORE pass 7 inlines `${ref:}` values), after pass 7 (a graph editor's YAML→graph import,
`hydraide`), and after construction. Each stop used to be its own function with its own
signature and its own idea of which input shapes it took — one was path-only, one built a list
root while another handed it back unbuilt, one parsed no YAML at all — so a caller had to know
five names to reach four states, and two consumers were measured holding the wrong one.

**Decision.** `load(data, *, until: Stage = "objects", context, scopes, solidify, return_paths,
texts)` is the one door (`texts`, the files a caller holds in memory, joined on 2026-09-30 —
record 25). `Stage = Literal["raw", "document", "settled", "objects"]` names the STATE handed
back (`_STAGES = get_args(Stage)` is the runtime tuple; an unknown value raises `ConfigurationError`
rather than defaulting to objects). `load` accepts a path, YAML text or already-parsed data of any
shape and runs the passes the input still needs; passes already applied are idempotent, so
`load(load(x, until="document")) == load(x)`. `return_paths=True` returns `(result, paths)` —
every file read for that call, in order, deduplicated, a scope-spliced include included. Inside
the engine, `materialize` (passes 7–9) and `settle` (pass 7) are the PREPARED-data functions
`load` calls — importable from `confluid.engine`, not exported — and the engine imports nothing
from the loader: `broadcast → engine → loader` is the only direction. Passes 5–6 (interpolation,
dotted-key expansion) run ONCE, in `load`, for the data and for an explicit `context`; the engine
entries run neither (the second walk cost 2.9 ms per 2,500-marker load — ~1 % — and went because a
pass has one home, not for speed). Consequence: interpolation is a document pass, so runtime kwargs
handed to `flow()` from code keep their text, for a bare type exactly as for a code-built marker.

**Consequences.** One name to learn, one signature to document, one row in the API index; every
stage takes every input shape (scope discovery no longer needs a file — `load("include:
base.yaml", until="raw")`); a list root builds. Two rules ride on the input shape, each pinned with
its con case: a `Path` instance, or a one-line `str` ending in `.yaml`/`.yml`, NAMES A FILE and a
missing one raises `ConfigFileNotFoundError` (a typo'd path must not parse as YAML text and load
as nothing), while a bare word (`load("hello")`) still parses as text. Cost: a `load()` on
already-loaded data re-runs passes 4–6 (idempotent, microseconds on a real document) — accepted
for one door.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- Every stop point is `load(x, until=<Stage>)`; `Stage` is the Literal, `_STAGES = get_args(Stage)`
  the one runtime tuple, an unknown stage raises `ConfigurationError`. Every stage takes a path,
  YAML text or parsed data, and passes already applied are idempotent. Never add a second entry
  name, or a stage reachable for one input shape only.
- Parsed-data input is COPIED on entry (`merger.document_copy`; markers through a memo, an
  explicit `context` through the same memo).
- Passes 5–6 run ONCE, in `loader._load`, for `data` and an explicit `context`; `engine.materialize`
  / `engine.settle` run neither, so runtime kwargs handed to `flow()` keep their text.
  (`tests/test_load_stages.py::test_the_engine_entries_run_neither_pass_5_nor_pass_6`,
  `::test_runtime_kwargs_of_a_bare_type_are_code_not_document`)
- A `Path`, or a one-line `str` ending in `.yaml`/`.yml`, NAMES A FILE at any length — a missing
  one raises `ConfigFileNotFoundError`; any other `str` is probed on the search tiers, else parsed
  as text (`loader._names_a_file`). (`tests/test_load_stages.py`)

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

**What you may change.** The stage NAMES (they are a Literal, one place). Not the shape: do not add
a second entry function for a stage, and do not make a stage reachable for one input shape only.

---

## 21. Expansion runs before interpolation

*2026-08-20*

**Context.** Interpolation (then pass 5) read the document BEFORE dotted keys nested (then pass
6), so `${train.lr}` answered with whichever literal `train.lr:` key existed at that moment —
while the returned tree answered with the expanded merge (document order, last wins). One
document, two answers (review 2026-08-19 PA8):

```yaml
train.lr: 0.2
train:
  lr: 0.1
x: ${train.lr}     # was 0.2 — the tree says 0.1
```

**Decision.** Expansion moved ahead of interpolation: `loader._load` runs hoist → expand → fold
→ interpolate. Two mechanisms keep the reference spellings whole across the new order:
whole-string `${ref:...}` strings become `Reference` markers BEFORE expansion
(`resolver.hoist_marker_placeholders` — purely syntactic, the same stage the `!ref:` tag already
occupies), and `fold_reference_kwargs` collapses from two runs to ONE (the dotted route through a
reference has landed by expansion; interpolation's aliasing of a bare reference runs with the
kwargs already folded).

**Consequences.** `${a.b}` and the returned document give one answer. A dotted write through any
OTHER unresolved `${...}` string is refused by `merger.expand_dotted_mapping` — the alternative
was silently clobbering the placeholder with a fresh dict; value substitution is not sharing, and
the refusal names `${ref:...}` as the sharing spelling. A dotted write's VALUE interpolates where
it LANDS: `train.lr: ${x.y}` resolves inside `train:`, so a competing `train.x.y` wins there —
the same answer a literal `lr: ${x.y}` written inside the block gets.

**Example.**

```yaml
proto: !class:Sink {v: 1}
use: ${ref:proto}     # hoisted to a Reference before expansion…
use.k: 5              # …so this folds into proto's own kwargs: {v: 1, k: 5}
```

**What you may change.** Not the order back — PA8 returns immediately — and not the hoist into a
lookup (it must stay syntactic: resolution before scope-settled data would bind against a tree
that still has inactive blocks). The dotted-write refusal may gain located positions when mapping
keys ever carry them; it must not become a silent clobber again.

---

## 22. The cascade knob has three settings — the middle one closes a `**kwargs` list to what the scan already reads

*2026-08-24*

**Context.** A `**kwargs` constructor makes the accept-list `None` = accept-EVERYTHING, so every
bare document key cascades onto every instance of the class. The knob had two settings: `True`
(the permissive default) and `False` (no cascade key ever lands). Neither fits the commonest
third-party shape — a library metric family whose base class consumes its kwargs with
`self.x = kwargs.pop("x", default)` and then refuses the leftovers. `broadcast=False` cuts off
the legitimate sweeps (`average:` meant for every metric); leaving it open let a training
config's `batch_size:` / `max_epochs:` / `run_name:` land on every metric instance (measured:
three unrelated keys absorbed into one metric's marker per run).

**Decision.** `broadcast` becomes the closed three-state `Union[bool, Literal["declared"]]`, on
`@configurable` and `register` alike, converted at the ONE site `decorators._broadcast_flags`
(any other string raises — a misspelled setting is truthy and would otherwise register a fully
OPEN class). `"declared"` stamps a mark that makes `_get_acceptable_keys` skip its
`var_keyword` early-return: the accept-list is built from `introspect.slots()` exactly as for a
class without `**kwargs`. Nothing is hand-listed and no new parser exists — the body-slot scan
already reads the base's `self.x = kwargs.pop("x", …)` assignments MRO-wide, so the parsed list
is precisely "what the class hierarchy declares".

A dataflow analysis of where `**kwargs` flows (following `super().__init__(**kwargs)` chains,
subtracting keywords the child re-binds) was rejected: confluid is a configuration utility, not
a compiler, and the scan's answer is already correct for the motivating shape because a
consuming base ASSIGNS what it accepts.

**Consequences.** Constructor ROUTING is deliberately untouched — which keys ride `**kwargs`
into the constructor follows the addressing rule (`engine._var_keyword_extras` never reads the
accept-list) — so marker-own kwargs and runtime kwargs behave identically with and without the
mark, and the base's own "unexpected keyword" refusal still fires for an addressed typo. What
DOES change beyond the bare-key cutoff: a block-delivered undeclared key takes the normal
declared-class route (a located warning, value dropped) instead of riding into a constructor
crash, and the settability predicates answer per-key (`accepts_any_key` → `False`). The closed
list is a strict SUBSET of accept-everything, so no key that did not land before starts landing.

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
# on_cpu: true   (bare)  -> still lands (a scanned base body slot)
# batch_size: 32 (bare)  -> no longer lands (declared nowhere in the hierarchy)
# !class:F1 {average: micro} -> the constructor, unchanged
```

**What you may change.** The set of slot kinds the closed list projects follows record 12's one
enumeration — change it there, never here. What must not come back: a second parser for
"kwargs-reachable names" beside the slot scan, or a per-class hand-written accept-list argument
(the declaration already exists in the class's own source; restating it is the drift record 12
removed).

---

## 23. A value's document spelling is registrable — dump-side only, the load side already exists

*2026-08-24*

**Context.** `dump()` degrades a value it cannot respell to a bare `{_target_: <module.qualname>}`
placeholder that reloads DEFAULT-constructed — a lie about the run the artifact records. Three
faithful spellings were hardcoded (a PathLike as its string, an Enum as its value, a numpy scalar
as `.item()`), and the next cases were framework values no hardcoded rule should know about: a
small tensor (a class-weights vector reloading as an EMPTY tensor), a metric collection (whose
required ctor argument is not reconstructible from live attributes — the reload CRASHED). Measured
in a real training run's resolved-config artifact: three placeholder types per run, one of them
unable to reload at all.

**Decision.** `register_dump_spelling(cls, spell)` — a per-type registry the emission consults.
`spell(value)` returns the value's document form: a `Target` marker or a plain YAML-clean value,
or `None` to decline (placeholder + warning stay, e.g. a tensor above a size cap). The load side
is deliberately NOT extensible: a spelling that emits an ordinary marker is rebuilt by the
existing build pass, so round-trip fidelity comes from machinery that already exists rather than
from a second, mirrored registry that could drift from it.

Two precedence rules close the holes the first implementation measured: a registered spelling is
THE document spelling of its type — it wins over the generic slot-walk reconstruction even for a
registered instance, because a spelling exists precisely where the generic walk gets the type
wrong (a `**kwargs` base whose body slots the constructor chain refuses back — torchmetrics'
`beta`); and a stamped instance that ESCAPES the discovery pre-walk (it surfaces only inside a
spelling's marker) renders via the object representer instead of degrading to a placeholder.

**Consequences.** The in-memory document (`to_markers()` / `configure()`) keeps live values
live — identity is what `configure()` maps settled values back onto; only text emission respells.
A recipe that lies (kwargs that do not rebuild the value) is invisible at dump time, so a recipe's
test MUST be a dump→load→equivalence round trip. The registry is a process-global like the class
registry; the test suite snapshots it per test.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- Opaque values dump by value where faithful (`_represent_opaque`: PathLike, Enum, numpy scalar);
  anything else is a placeholder plus one warning per type. `register_dump_spelling` is the
  type's document spelling: built-ins win over it, it wins over the generic reconstruction; it is
  dump-side only — no load-side hook, and `to_markers()`/`configure()` keep live values.
  (`tests/test_dump_spellings.py`) §23.

**Example.**

```python
def tensor_from_values(values, dtype="float32"):     # the reload target — a plain callable
    return torch.tensor(values, dtype=getattr(torch, dtype))

register_dump_spelling(
    torch.Tensor,
    lambda t: None if t.numel() > CAP else Target(
        tensor_from_values, values=t.tolist(), dtype=str(t.dtype).removeprefix("torch.")),
)
# class_weights: {_target_: torch.Tensor}            # before — reloads as an EMPTY tensor
# class_weights: {_target_: ...tensor_from_values,   # after — reloads as the exact vector
#                 values: [1.03, 0.86, ...], dtype: float32}
```

**What you may change.** The set of built-in spellings (they win over the registry and may grow);
the consult sites may not shrink to one — both emission branches reach values the other cannot.
What must not come back: a LOAD-side hook mirroring this registry (the marker IS the load path),
or respelling inside `to_markers()` (it would hand `configure()` a rebuilt value where identity
is the contract).

---

## 24. A deferred marker remembers its last build — one recipe + one argument set = one object

*2026-08-24*

**Context.** A `PartialClass` was a pure factory: every explicit `flow()` built a fresh object,
and build-once semantics were the caller's job (flow, then write the live object back into the
slot). Measured in a real training stack, that idiom was applied inconsistently — some slots
wrote back, others quietly rebuilt their loss or optimizer on every call — and the factory
semantics contradicted the intuitive reading of a marker: one recipe, one object, unless
something about the call changes. The user ruled for the intuitive reading, runtime arguments
included: `flow(t, logger=x)` twice must build once.

**Decision.** The marker remembers its LAST build in a `WeakKeyDictionary` keyed by the marker
itself, as a `(fingerprint, object)` pair. The fingerprint is the full call shape — recipe
kwargs, positional runtime args, runtime kwargs, the ambient solidify-suppression flag — with
scalars compared by value and everything else by identity (`==` on an arbitrary object is not
safe: a tensor answers with a tensor). A marker-valued recipe entry is fingerprinted
recursively, because `configure()` tunes nested recipes in place and a tune must always
invalidate. One entry per marker, replaced on any change — a keyed table would grow unboundedly
and need hashing of arbitrary objects.

The weak keying makes two properties structural rather than rules: a marker COPY is a new key,
so copies never share a build (the per-host ctor-default copy, the document copy and
`to_markers` needed zero exclusion code), and the entry dies with its marker. The snapshot's
strong references to the compared values are the id()-pinning rule satisfied by construction —
identity is compared between live objects, never raw addresses. `random=True` classes are
exempt (their contract is re-execution), and EAGER `Target` markers keep their per-pass-only
memoization — the cache is the DEFERRED marker's contract.

**Consequences.** The write-back idiom becomes unnecessary but stays harmless. A caller wanting
a cache hit passes the same objects — which is also the honest definition of "same arguments";
`params=model.parameters()` yields a fresh generator per call and therefore always rebuilds.
Sharing across DIFFERENT markers keeps its one spelling, `!ref:`. The store is deliberately not
a per-pass cache: clearing it per pass would defeat the contract.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **Repeat flows of a deferred marker are cached (user ruling 2026-08-24):** one recipe + one
  argument set = one object, one entry per marker in `engine._PARTIAL_BUILD_CACHE`. `random=True`
  re-executes; a marker copy never shares a build (no copy-site exclusion code); an eager `Target`
  keeps per-pass memoization; the store is NOT a `register_pass_cache` member.
  (`tests/test_partial_cache.py`; `docs/targets.md`) §24.

**Example.**

```python
t = PartialClass(Trainer, max_epochs=3)
d = flow(t, logger=x)
e = flow(t, logger=x)        # e is d — built ONCE
f = flow(t, logger=y)        # different argument -> fresh build, replaces the entry
t.kwargs["max_epochs"] = 5   # a tune
h = flow(t, logger=y)        # recipe changed -> fresh build
```

**What you may change.** The scalar set may grow (a frozen dataclass of scalars, say) — by-value
comparison is safe exactly where equality is total and returns a bool. What must not come back:
equality comparison of arbitrary objects in the fingerprint, a multi-entry table, a cache that
survives its marker, or respelling this as a second sharing mechanism — `!ref:` remains the one
spelling of sharing between config sites.

---

## 25. A caller can hand `load` the texts of the files it holds — nothing is staged on disk

*2026-09-30*

**Context.** A program that edits configuration — an editor holding a document split across
several files — keeps every edit in memory until the user saves. `include:` read its target from
disk only, so a file that so far exists only in the editor (a part the user just moved into a file
of its own, not yet saved) could not be loaded at all. The one way around it open to such a caller
was to STAGE: write each held text into the folder for the length of the load, then put the disk
back. Measured 2026-09-30 with a script that loads one entry file on disk plus one held include,
staged vs. handed over (the document lists its own folder from a `solidify()`, i.e. DURING the
load):

```text
folder during a staged load:      ['demo.yaml', 'prep.steps.yaml']
folder during load(texts=...):    ['demo.yaml']
staged load, read-only folder:    PermissionError: Permission denied
load(texts=...), read-only folder: ok
disk after two overlapping staged loads: steps: A-unsaved
```

Three failures, each inherent to staging rather than to that script: every load shows the
unsaved file to every other reader of the folder (a file watcher, a version-control status, a
second process); a folder the caller may read but not write cannot be loaded at all; and two
overlapping loads of one file corrupt the disk — the second one snapshots the first one's staged
text as the "original" and restores it last, leaving an unsaved edit on disk that nobody saved.
Making staging safe takes a process-wide lock that serializes every load, save and read of the
files — and still leaves the first two.

**Decision.** `load(..., texts=None)` — keyword-only, every overload — maps a file's path to the
text to use for it. Keys are resolved once (`Path(key).expanduser().resolve()`), so a relative or
`~` key names the same file as the absolute path. The resolved map rides a `_HELD_TEXTS`
ContextVar set for the call, the pattern `_INCLUDE_ACCUMULATOR` already uses, and exactly two
sites read it: `_exists`, the probe `resolve_config_path` runs for every search-tier candidate (and
the two probes built on the resolver — a scope block's deferred-include anchoring and the
suffix-less "does this string name a file?" test), so a held file exists AT ITS OWN TIER; and
`_load_config_file`, which parses the held text through a stream carrying the real path as its
name (`_HeldStream`) — exactly what `open(path)` hands PyYAML, so every `file:line:col` and every
YAML error mark names the real file. Nothing downstream changed: circular-include detection, the
include accumulator (`return_paths`), the not-found message for a file that is not held. Two
shapes are refused because they could only be guessed at: a text that is not a `str`, and two
keys naming one file with different texts. This is an I/O option — not a YAML spelling, not a
precedence rule, not a tag — so it sits inside the "configuration utility, not a compiler" ruling.

**Consequences.** A caller holding files needs no lock and no write permission, and the folder
never shows a file the user has not saved. A held file wins over the same file on disk and never
jumps a tier (a held `./common.yaml` still loses to `graph/common.yaml` on disk for an include
written in `graph/`). A load run INSIDE the call — a `solidify()` that loads a file — sees the
same texts, because a ContextVar is inherited by the call's own code; another thread's call sees
its own. The parameter is typed as a union of three `Mapping`s because a `Mapping`'s key type is
invariant: `Mapping[Union[str, Path], str]` alone refused a caller's `Dict[Path, str]` (measured,
mypy `arg-type`). With `texts=None` the only new work is a ContextVar read for a candidate that
does not exist on disk. The one identity is the resolved path AS SPELLED: `Path.resolve()` follows symlinks but keeps letter
case, so on a filesystem that ignores case a key spelled `Prep.steps.yaml` does not match
`include: prep.steps.yaml` — measured 2026-09-30 on macOS: with that file on disk the include read
the disk text and the held one went unused; with none on disk the include was not found. It is a
documented limit (`docs/interpolation.md` → "Spelling"), not a second identity: matching by what
the disk says is the same file (inode, case-folding) would need the file to exist, which a held
file need not.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- `texts=` (held, unsaved files): read at exactly two sites — `loader._exists` and
  `_load_config_file` (via `_HeldStream`, so every location names the real file). A NEW site that
  reads a config file MUST read through `_held_text`. Never stage a held text on disk. A key
  matches the resolved path as spelled (documented limit on case-folding disks).
  (`tests/test_held_texts.py`)
- **One search resolver:** every relative config path (entry and each `include:`) goes through
  `loader.resolve_config_path`; existence is `loader._exists` (it sees held texts) — never a bare
  `.exists()`. Tests sandbox `XDG_CONFIG_HOME`/`XDG_CONFIG_DIRS`/`HOME` and chdir into `tmp_path`.
  (`tests/test_search_paths.py`; tiers in `docs/search-paths.md`)

**Example.**

```python
from pathlib import Path

from confluid import load

graph = Path("graph")                                  # on disk: graph/flow.yaml = "include: prep.steps.yaml"
texts = {graph / "prep.steps.yaml": "steps: 2\n"}      # held, never saved
doc = load(graph / "flow.yaml", until="document", texts=texts)   # {'steps': 2}; nothing written
load(graph / "flow.yaml", until="document")            # ConfigFileNotFoundError — not on disk
```

**What you may change.** Which sites consult the held texts — a NEW site that reads a config file
must read through `_held_text` too, or it silently reads the disk behind the caller's back. What
must not come back: writing a held text to disk so a load can see it, a second identity for a file
(keys are resolved paths, full stop), or held texts outliving the call that received them.

---

## 26. An annotation reaches a reader as a type or `Any` — never as text

*2026-08-13; nested forward references 2026-08-20*

**Context.** Every slot reader asks a question OF an annotation: is this slot deferred
(`Partial[T]`)? mandatory? does it take a list or a mapping? Two spellings put a *string* where
a type belongs, and both reached the readers as text:

- a **quoted** annotation (`thing: "Thing"`, or a body slot `self.x: "Optional[str]"`) — its
  AST node is a string constant, so evaluating it returned the text, and the forward-reference
  check let a plain `str` through;
- **PEP 563** (`from __future__ import annotations`) turns every annotation in a module into a
  string, and `typing.get_type_hints` is all-or-nothing: one name imported only under
  `TYPE_CHECKING` made it raise, and every parameter of the class fell back to its raw string.

A string answers *no* to every question a reader asks, and nothing raises. So one unrelated
unresolvable name cost a whole class its deferral marks and its container routing: a deferred
optimizer slot was built eagerly, an addressed list was refused. The same failure had two more
homes: `marked_param_names` ran its own `get_type_hints`, and a forward reference nested in a
subscript (`Partial["Optim"]`) is never a plain string, so the quoted-annotation path never
fired for it.

**Decision.** `introspect.resolve_string_annotation` is the one resolver for both spellings,
with the scope and the degradation `resolve_ast_annotation` already had: each annotation
resolves in the defining function's globals or degrades to `Any`; it never comes back as a
`str`. `marked_param_names` projects from `slots()` (filtered to `source == "signature"`)
instead of reading hints itself — record 12's one enumeration, applied to the last private
read. A forward reference nested in a subscript is evaluated in the same scope before degrading
(`_evaluate_forwardrefs`, through `get_type_hints` on a probe function, extras kept). And
`resolve_ast_annotation` unwraps (`inspect.unwrap`) before reading `__globals__`: the validation
wrapper's globals are confluid's own, and reading them typed every body slot `Any`.

**Consequences.**

- An unresolvable name costs only its own slot: that slot becomes `Any` (no deferral mark, no
  container routing), and every other slot of the class keeps its type.
- `slots()` is best-effort by design; `to_pydantic` keeps its documented contract and raises
  `IntrospectionError` (its probe still calls `get_type_hints`). For the example below:
  `IntrospectionError: Cannot introspect Trainer.__init__: name 'Thing' is not defined`, so the
  class constructs with validation OFF and says so once at WARNING (see [Validation](validation.md)).
- A body slot spelled identically to a constructor parameter gets the same answer, deferral
  included.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **An annotation is a type or `Any`, never text:** `introspect.resolve_string_annotation` is the
  one resolver for quoted annotations and PEP 563; a nested ForwardRef is evaluated
  (`_evaluate_forwardrefs`); `marked_param_names` projects from `slots()`; `resolve_ast_annotation`
  must `inspect.unwrap` before reading `__globals__`. (the string-annotation group in
  `tests/test_introspect.py`) §26.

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

**What you may change.** The scope an annotation resolves in (adding a namespace, say), as long
as both spellings keep going through the one resolver. What must not come back: a reader that
calls `get_type_hints` privately, or any path on which an annotation reaches a reader as a `str`.
Pins: the string-annotation group in `tests/test_introspect.py` (fixtures in
`tests/pep563_helpers.py`), incl. `::test_one_unresolvable_hint_does_not_punish_the_whole_signature`
and `::test_a_quoted_forward_ref_INSIDE_a_subscript_keeps_the_deferral`;
`tests/test_pydantic_export.py::test_an_unresolvable_annotation_still_raises_introspection_error`.

---

## 27. A key shape that would load as silent data is refused at parse time, at one site

*2026-08-15; extended 2026-08-20*

**Context.** The reserved-key format exists to end silent degradation (record 11): a malformed
marker raises instead of loading as something plausible. Several key SHAPES still slipped
through, each loading as data with no error:

- **A duplicate key.** PyYAML keeps the last value. Two `include:` lines lost a whole file, and
  the surviving key sat at the FIRST occurrence's position, which inverted the later-line-wins
  rule.
- **A reserved key inside a dotted key** (`model._target_: Box`). The conversion to markers runs
  while the YAML is parsed and dotted keys are expanded afterwards, so `_target_` ended up as a
  literal key of a plain dict.
- **`_partial_` beside `_ref_` / `_scope_` / `_notscope_`.** Each of those discriminators returns
  before the `_target_` branch reads the modifier, so it was dropped and the node flowed EAGERLY.
- **A `<<:` merge from a tag-spelled anchor.** A YAML merge copies keys, never a tag, so the
  merged node loaded as an inert dict, while the same merge from a reserved-key anchor became a
  marker.
- **An empty dotted segment** (`a..b`) minted a `''` key nothing can address.

**Decision.** Refuse each shape with a located `ConfigurationError`, at ONE site:
`loader._refuse_malformed_keys`. Both mapping constructors call it — `map_constructor` for
untagged mappings (before the fast path to PyYAML), and `_str_keyed_mapping`, the one helper the
four tag constructors share — so the two spellings cannot drift apart. The `_partial_` check sits
in `_reserved_to_marker` right after the discriminator is chosen, before the per-discriminator
branches. Two identity rules keep the duplicate check honest: a key is `(tag, value)`, so `1:`
and `"1":` are different keys; and merge keys are skipped, because a merged key the node also
writes literally is an override, not a duplicate.

Repair was rejected. Re-converting a reserved key after dotted expansion would be a second
conversion site (record 11 allows exactly one), and a marker built there has no YAML node, so
every later error about it would lose its `file:line:col`.

**Consequences.**

- A document is valid or invalid independently of the run's `--scope`: the refusals are
  parse-time, so an inactive scope block is checked too.
- The false-positive guards are pinned beside each refusal: only the six reserved names are
  special (`model._custom_: 3` and `model.size: 3` load), a dotted kwarg merging into a marker
  written as a nested block still builds, and a scope block without `_partial_` is untouched.
- A dotted write INTO a list (`a.0: 99`) is not a key shape the parser can see; it is refused at
  expansion, in `merger.expand_dotted_mapping`.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- Every parse-time key-shape refusal lives in `loader._refuse_malformed_keys` (called from
  `map_constructor` and `_str_keyed_mapping`): duplicate keys (identity `(tag, value)`, merge keys
  skipped), a reserved key in any segment of a dotted key, an empty dotted segment, a `<<:` from a
  TAG-spelled anchor. A new key-shape rule goes there; a new mapping-building constructor goes
  through `_str_keyed_mapping`. Never re-convert a reserved key after expansion. A dotted write
  into a list is refused in `merger.expand_dotted_mapping`. (the P16 and duplicate-key groups in
  `tests/test_plain_format.py` / `tests/test_loader.py`;
  `tests/test_merger.py::test_a_dotted_write_into_a_list_is_refused`) §27.

**Example.**

```yaml
include: a.yaml
lr: 0.1
include: b.yaml     # duplicate key 'include' at main.yaml:3:1 (first written at line 1) …
                    #   write ONE key with a list: include: [a.yaml, b.yaml]
```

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

**What you may change.** The wording of each message, and the set of refused shapes — a new
key-shape rule is added inside `_refuse_malformed_keys`. What must not come back: a refusal added
to one caller only, a mapping-building constructor that bypasses `_str_keyed_mapping`, or a
repair step that re-converts reserved keys after expansion. Pins: the duplicate-key group in
`tests/test_loader.py`; the P16, P10 and merge-key groups in `tests/test_plain_format.py`;
`tests/test_loader.py::test_an_empty_dotted_segment_is_refused`;
`tests/test_plain_format.py::test_a_merge_from_a_TAG_spelled_anchor_is_refused`;
`tests/test_merger.py::test_a_dotted_write_into_a_list_is_refused`.

## 28. A string accepted for a number or a bool reaches the object as that value

*2026-10-03; bools 2026-10-04; inside containers 2026-10-13*

**Context.** The constructor wrap validates a call's arguments against `to_pydantic(cls)` and then called the real
`__init__` with the arguments as given. Pydantic's lax mode accepts the text of a number for an `int` / `float` field
and `"false"` / `"0"` / `"off"` for a `bool` one, so validation passed and the object held the text:
`Optimizer(lr="1e-4").lr == "1e-4"`, `Loader(shuffle="false").shuffle == "false"` — which is truthy. YAML 1.1 makes
the number case common — `1e-4`, `5220e6` and `40.0e6` are strings to it (a float needs a dot and a signed exponent) —
so a document that looks numeric built objects holding strings, `dump()` wrote them back as strings, and arithmetic
failed far from the document (`"5e3" - "1e3"` is a `TypeError`). A value set after construction through
`configure()` behaved the same. The first fix read the top-level value only, so the same text one level down —
`freqs: [2400e6, 2480e6]` for a `List[float]`, the most common number parameter in a signal config — still built a
list of strings, `span[1] - span[0]` still raised, and `dump()` still wrote the text back.

**Decision.** Validation hands back the conversion it made — for strings that became numbers or bools only, at any
depth of a plain `list`, `tuple` or `dict`. `validation._accepted_scalar` is the one leaf predicate (a `str` that
validated into an `int`, `float` or `bool`); `validation._accepted_value` walks a container beside the value the
schema validated it into, element by element and key-value pair by pair, replaces those leaves (a mapping's keys
too) and rebuilds the container AS GIVEN — a list given to a `Tuple` field stays a list — returning the original
object itself when nothing changed. `validate_kwargs` returns the kwargs whose value changed, the `__init__` and
function wrappers rebind those arguments (positional ones included) before the call and in the captured
`__confluid_kwargs__`, and `validate_setattr` returns the value `configure()` sets. Rejected: adopting every value
pydantic validated (it would also turn an `int` into a `float`, a list into a tuple, a `str` into a `Path` — changes
nobody asked for, across every class); reading `1e-4` as a float in the loader (YAML 1.2's rule — but then a `str`
parameter given `1e3` would be refused, and only documents would be fixed, not Python callers); a per-class opt-in;
pairing a `set`'s elements (it has no order, and `"1"` and `"01"` both validate into `1`).

**Consequences.** A number-like or true/false string can no longer reach a number or bool parameter as text through
any validated path, inside a list, tuple or mapping included. What validation did not check is untouched: under
`"off"` nothing is converted, a value refused under `"warn"` passes as given, a container holding a deferred marker is
skipped whole (validated at flow time, so never converted here), and a plain attribute assignment in Python is not
confluid's to see. A `str` parameter, a `Union[float, str]` or `Union[bool, str]` (pydantic's smart union keeps the
exact `str` match) and every non-string value keep their identity; so does a container the walk cannot pair — a
`set`, a list or dict subclass, or one the schema resized.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **A string accepted for a number or a bool is passed as that value — at any depth of a plain list, tuple or
  dict.** `validation._accepted_scalar` is the leaf predicate (a `str` that validated into an `int`/`float`/`bool`);
  `validation._accepted_value` walks a container beside its validated twin, replaces those leaves (keys too), rebuilds
  the container AS GIVEN and returns the original object when nothing changed. `validate_kwargs` returns the kwargs
  that changed; both wrappers pass — and capture — those, and `validate_setattr` returns the value `configure()` sets.
  Never adopt pydantic's other coercions (an `int` for a `float` stays an `int`, a list for a `Tuple` stays a list, a
  `Union[float, str]` or `Union[bool, str]` keeps its text); a `set` or a container holding a marker is left as given;
  nothing under `off`, nothing after a `warn` failure. §28. (`tests/test_accepted_strings.py`)

**Example.**

```python
@configurable
class Optimizer:
    def __init__(self, lr: float = 1e-3, name: str = "sgd", nesterov: bool = False) -> None:
        self.lr, self.name, self.nesterov = lr, name, nesterov

Optimizer(lr="1e-4").lr                          # 0.0001 (before: '1e-4')
Optimizer(nesterov="false").nesterov             # False (before: 'false', truthy)
load("!class:Optimizer {lr: 1e-4, name: 1e3}")   # lr=0.0001; name='1e3' stays text
Optimizer(lr=1).lr                               # 1 — an int, as given

@configurable
class Bank:
    def __init__(self, freqs: List[float] = None, span: Tuple[float, float] = (0.0, 1.0)) -> None: ...

load("!class:Bank {freqs: [2400e6, 2480e6], span: [1e6, 5e6]}")
#   freqs=[2400000000.0, 2480000000.0]  (before: ['2400e6', '2480e6'])
#   span=[1000000.0, 5000000.0]         — the list it was given, not a tuple
Bank(freqs=[1, "2e0"]).freqs                     # [1, 2.0] — the int stays an int
```

**What you may change.** Which validated types count as the value a string stands for — widen `_accepted_scalar`
only with a measured case — and which containers the walk pairs, with a pairing rule that cannot pick the wrong
element. Not: adopting pydantic's coercions for non-strings, converting where nothing was validated, or changing a
container's type. Pin: `tests/test_accepted_strings.py`.

## 29. A class met again while its model is built is a forward reference

*2026-10-04; resolved in the models' own module 2026-10-13*

**Context.** `to_pydantic` builds a class's model by converting each parameter's annotation, and a parameter typed
with another `@configurable` class becomes `Union[TheClass, to_pydantic(TheClass)]`. A model reached the cache only
when its build finished, so a field naming its own class — a tree node's `children: Optional[List["Node"]]` — started
the same build again, and again, until Python's stack ran out (`RecursionError`). Two classes holding each other did
the same. The failure was wide: `model_json_schema()` of the class and of every class holding it raised, and the
constructor-validation hook, which catches a mirror that cannot be built, silently stopped validating them.

**Decision.** The classes whose model is being built are tracked (`_IN_FLIGHT`); meeting one of them again names its
model by a `ForwardRef` unique to the class, instead of building it. Every generated model is created in the module
`confluid._models` (its `__module__`), and a finished build registers its model there under that reference — the
namespace pydantic's own `model_rebuild()` resolves a forward reference in, so no private pydantic argument carries
it. The model waits (`_WAITING`) until `model_rebuild()` resolves every reference it holds; only then is it published
to the lock-free cache. Rejected: returning the in-flight model class itself (it does not exist until `create_model`
returns); handing the references to `model_rebuild` through its private `_types_namespace` parameter (the first fix
did — pydantic may drop the parameter in any 2.x release, and the day it does every recursive class fails, measured
2026-10-13 as `TypeError` from `to_pydantic` and `PydanticUserError: NodeConfig is not fully defined` from the
constructor); names in `pydantic_export`'s own namespace (a real module's globals should not grow generated names,
which is why `_models` holds nothing else); a depth limit (a schema cut at depth N is a different schema).

**Consequences.** A recursive class has a finite schema (`$defs` holding its model once, a `$ref` to itself) and
validates a nested document at every depth; its constructor is validated again. Another thread never receives a model
that cannot validate yet: a waiting model is visible only to the build holding the lock (the reentrant re-entry of a
nested field). A failure after the build — pydantic refusing to resolve the references — is treated like a failed
build: the waiting models and their names are dropped, the next call builds afresh, and meanwhile the constructor
degrades to validation off with one WARNING (never a half-built model handed out as finished, which the first fix
did). A generated model reports `__module__ == "confluid._models"`.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- A class met again while its own model is being built (a field naming its own class, two classes holding each
  other) is a `ForwardRef` to its model (`_IN_FLIGHT`), never a second build. Every model is created in
  `confluid._models` and its reference registered there as a name, so pydantic's PUBLIC `model_rebuild()` resolves
  it — never a private pydantic parameter (`_types_namespace` was one). The models wait in `_WAITING` (seen only
  under the lock) until every reference resolves, and only then reach `_MODEL_CACHE`; a failed build OR publish
  drops the waiting models with their names. `cache_clear` clears the cache, the waiting table and the names.
  (`docs/architecture.md` §29; `tests/test_pydantic_export.py::test_a_class_that_contains_itself_has_a_finite_model`,
  `::test_two_classes_that_refer_to_each_other_share_their_models`, `::test_only_finished_models_are_handed_out`,
  `::test_a_failed_build_leaves_nothing_waiting`, `::test_a_reference_resolves_through_pydantic_public_api_only`,
  `::test_the_models_live_in_confluid_models_and_name_their_references`,
  `::test_a_failed_publish_leaves_nothing_waiting_and_the_constructor_degrades`)

**Example.**

```python
@configurable
class Node:
    def __init__(self, value: int = 0, children: Optional[List["Node"]] = None) -> None:
        self.value, self.children = value, children

Model = to_pydantic(Node)                                    # before: RecursionError
Model(children=[{"value": 2, "children": [{"value": 3}]}])   # validates every level
Node(children=[Node(), "not a node"])                        # ValidationError — the constructor is checked again
```

**What you may change.** How the reference is spelled, and the module that holds it. Not: publishing a model before
its references resolve, a second build of a class while its first is in flight, or a private pydantic parameter.
Pins: `tests/test_pydantic_export.py` (the four cycle tests,
`::test_a_reference_resolves_through_pydantic_public_api_only`,
`::test_the_models_live_in_confluid_models_and_name_their_references`,
`::test_a_failed_publish_leaves_nothing_waiting_and_the_constructor_degrades`).

## 30. The reserved key names live in a leaf module

*2026-10-13*

**Context.** The loader parses the reserved keys (`_target_`, `_partial_`, `_ref_`, `_scope_`, `_notscope_`, and
the removed `_clone_` it still refuses), and it imports the resolver at the top of the file. The resolver (a quoted
marker's refusal names the plain spelling to write) and the dumper (a dump emits the plain spelling) need the same
names, and the only way to take them from `loader` without a circular import was a function-local import — three of
them, in two modules, existing for four strings. A function-local import is the workspace's escape hatch for a real
cycle; here the cycle was manufactured by where the strings lived.

**Decision.** `confluid.keys` holds the names and `RESERVED_KEYS`, and imports nothing from confluid. The loader,
the resolver and the dumper import from it at the top of the file; the loader keeps what is about PARSING the keys
(`_DISCRIMINATORS`, the marker gate, the refusals). Rejected: leaving the lazy imports (each one is a line a reader
must explain, and the explanation was "to dodge the loader"); moving the names into `fluid` (the markers do not own
their YAML spelling — `spelling` and `hydraide` convert between two spellings of the same marker).

**Consequences.** `resolver` and `dumper` no longer import `loader` at all. The names have one home, so a literal
`"_notscope_"` in the resolver's refusal became `NOTSCOPE_KEY`. The names stay reachable as `confluid.loader.TARGET_KEY`
because the loader imports them, not because it defines them. No module but `keys` writes a reserved key as a string
literal any more — `spelling` (its `_RESERVED` tuple and every comparison), `pydantic_export` (the plain-marker form)
and `fluid` (a scope block's `repr`) spell them by the constant, pinned by a token scan of the package.

**Example.**

```python
from confluid.keys import RESERVED_KEYS, TARGET_KEY

RESERVED_KEYS                 # frozenset({'_target_', '_partial_', '_ref_', '_clone_', '_scope_', '_notscope_'})
{TARGET_KEY: "pkg.Model"}     # the plain spelling the dumper writes and the resolver names in a refusal
```

**What you may change.** The set of names, together with the loader's gate that reads it. What must not come
back: an import of anything confluid into `keys`, a function-local import of `loader` in a module below it, or a
reserved key written as a string literal outside `keys`. Pin: `tests/test_layering.py`.

## 31. A placeholder's fallback is author text, and may hold placeholders

*2026-10-14*

**Context.** A placeholder was matched by one regex, `\$\{([\w.\[\]-]+)(?::([^}]+))?\}`: its arg ended at the first
`}`. A fallback reading another variable — the spelling a run directory with a default needs,
`${env:RUN_DIR,${env:PROJECT_ROOT}/runs}` — came out as silent garbage: `${env:PROJECT_ROOT/runs}` with `RUN_DIR`
unset, `<RUN_DIR>/runs}` with it set, and no error either way. A bare `$VAR` in a fallback stayed as text, though a
fallback is written by the author like any other string.

**Decision.** The user asked confluid to support the nested spelling (2026-10-14) — OmegaConf's, not a new grammar.
A placeholder is found by `_scan_placeholder`: a `${` inside its arg opens a nested placeholder whose `}` does not
close the outer one; any other brace stays text, so an arg holding no `${` ends at its first `}` exactly as the regex
read it. A fallback is read by `_resolve_fallback`, only on a miss, as author text: nested placeholders and bare
`$VAR` resolve; a fallback that is one placeholder keeps that value's type, any other is substituted text parsed like
a plain fallback. When a nested placeholder misses, the outer one misses too and stays as written — never a value half
substituted. Rejected: refusing nested fallbacks with a located error (the spelling is common, and unambiguous); a
conditional "append when set" form (`${RUN_DIR:+...}`: a new spelling, which the ruling "a configuration utility, not
a compiler" rules out).

**Consequences.** One scanner serves the whole-string match, the embedded substitution and the `${ref:}` hoist. A
bare `$VAR` in a fallback now expands (`${X:$HOME/x}` read `$HOME/x` before). Interpolation stays single-pass: the
fallback is author text, and a VALUE substituted into it is never scanned again. A `${ref:...}` inside a fallback is
refused.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **A placeholder's fallback is author text (user request 2026-10-14):** read by `resolver._resolve_fallback` only on
  a miss — its nested `${...}` and bare `$VAR` resolve, a lone placeholder keeps its type, a nested miss leaves the
  OUTER placeholder as written, a `${ref:}` in it is refused. A placeholder is found by `resolver._scan_placeholder`
  (a `${` inside an arg nests; any other brace is text), the one scanner for whole, embedded and hoisted
  placeholders — never a regex again. §31. (`tests/test_placeholder_fallbacks.py`)

**Example.**

```python
from confluid import load

load("runs: ${env:RUN_DIR,${env:HOME}/runs}/raidar")["runs"]       # RUN_DIR unset -> '/Users/me/runs/raidar'
load("p: ${env:A,${env:B}}/x")["p"]                                # both unset   -> '${env:A,${env:B}}/x'
```

**What you may change.** Which resolver names take a fallback. What must not come back: a regex that ends an arg at
its first `}`, a fallback read before the placeholder misses, a partly substituted fallback, or a second scanner.
Pin: `tests/test_placeholder_fallbacks.py`.


## 32. A graph as a Python script is written from `dumpable_kwargs`

*2026-10-24*

**Context.** A consuming project exports the generator settings it measured from a recording in three forms: a run
config, the settings document, and a Python script a reader can edit and run without confluid's loader. The first two
are `dump()`; nothing wrote the third.

**Decision.** `dump_python(obj)` writes constructor calls whose keyword arguments are `dumpable_kwargs` of each object
— the reconstruction `dump()` uses — and consults the registered dump spellings the same way (a `Target` becomes a
call, a plain value is written as that value). A class is imported by `module.qualname` only when that path imports
back to the class itself; two classes of one name are imported under an alias. An object met twice is a variable, so
the script's graph shares it. Everything else a script cannot build — an object with no reconstruction, a set, a
deferred marker, a cycle, a class with no importable path — is a `PythonDumpError` naming the path from the variable.
Rejected: emitting `confluid.load("""<dump>""")` (a script with the settings inside a string is not code a reader
edits); a placeholder for an opaque value as `dump()` writes (a script that runs and builds something else is worse
than a refusal).

**Consequences.** The contract is measurable: `dump(<what the script builds>) == dump(<the original>)`. A deferred
marker held as an attribute is not written: a script builds objects, and a marker means "build later".

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **`dump_python()` reads the graph through `dumpable_kwargs` and the dump spellings, never a walk of its own.** The
  script's graph must `dump()` to the original's document; a value a script cannot build is a `PythonDumpError` naming
  its path from the variable name — never a placeholder. A class is imported by `module.qualname` only when that path
  imports back to the class itself. (`tests/test_python_dump.py`; `examples/python_script/`)

**Example.**

```python
from confluid import dump_python

print(dump_python(Mixture(tones=[Tone(frequency_hz=2.4e9)]), name="mixture"))
# from shapes import Mixture, Tone
#
# mixture = Mixture(tones=[Tone(frequency_hz=2400000000.0, level_db=0.0)], duration_s=0.01)
```

**What you may change.** The line width (100) and the variable names of shared objects. What must not change: the
arguments come from `dumpable_kwargs`, never a walk of their own, and a value a script cannot build is refused. Pin:
`tests/test_python_dump.py`.

## 33. A config shipped by an installed distribution is named `pkg://<distribution>/<path>`

*2026-10-26*

**Context.** A consuming project's configs included another project's configs by relative paths
(`../../../other-project/config/a.yaml`). That holds only where both checkouts sit side by side: on a machine that
installs the projects from wheels there is no `other-project/` folder, and the include is `Not found`. The configs had
to travel in the wheels, and an include had to name a file by what is installed rather than where a checkout lies —
user request, which authorized the new spelling under the "configuration utility, not a compiler" ruling.

**Decision.** `pkg://<distribution>/<path>`: the distribution's name as `pip install` takes it and the file's path in
that project's folder. `resolve_config_path` — the one path probe — hands it to `packages.resolve_package_reference`,
which reads the distribution's own install metadata: an editable install's `direct_url.json` (PEP 610) gives the
checkout, read in place (a build-left `<project>.egg-info` beside a `pyproject.toml`, which a process started in that
folder finds first and which shadows the install's metadata, counts as that checkout too); any other install is a wheel, and the file is the `RECORD` entry ending in
`share/<normalized name>/<path>` (wheels ship configs as `data` files there). Only that distribution's files are
searched, so two distributions whose names share a prefix (`shared`, `shared-5g`) never read each other's. A miss
raises naming the distribution, its version and the file; `..` is refused. Rejected: a path relative to an import
package (`importlib.resources`) — several distributions share one import namespace, and a project's `config/` and
`examples/` lie outside its package folder; searching every installed distribution for the path (a file of one
project would be found under another's name); `sys.prefix/share/...` without `RECORD` (a user or `--target` install
puts data elsewhere).

**Consequences.** The same document reads the checkout's file in a workspace of editable installs and the shipped copy
elsewhere. A distribution's relative includes keep working inside its shipped copy, since the copy keeps the project's
layout. A file the wheel does not list is not found, even if it lies in the folder. A held text (`texts=`) is never a
`pkg://` file.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **A `pkg://<distribution>/<path>` config is the file that distribution ships (user request 2026-10-26):**
  `resolve_config_path` hands it to `packages.resolve_package_reference` before any tier — an editable install's
  checkout (`direct_url.json`), else the `RECORD` entry ending in `share/<normalized name>/<path>`. Only the named
  distribution's files are searched (never a prefix-sharing neighbour); a miss is a `ConfigFileNotFoundError` naming the
  distribution and version, `..` a `ConfigurationError`; an include's miss is prefixed with the including file. Never
  add a second lookup order or a search across distributions. §33. (`tests/test_package_includes.py`)

**Example.**

```python
from confluid import load, resolve_config_path

resolve_config_path("pkg://shared-configs/config/base.yaml")
# editable:  /home/me/shared-configs/config/base.yaml
# wheel:     /home/me/.venv/share/shared-configs/config/base.yaml
load("pkg://shared-configs/config/base.yaml")
```

**What you may change.** The messages. Not a second lookup order, not a search beyond the named distribution, not a
`..` escape. Pin: `tests/test_package_includes.py`.

## 34. The instance walk spells every step as a dotted segment, in the path grammar's own form (2026-10-28)

**Context.** `get_hierarchy_from_instance` walks a live object graph and reports `{path: (type, value, doc)}`.
Its four container branches did not agree on how a step is spelled. A dict walked at the TOP level wrote
`processor.Parent.tag` — a plain dotted segment per key, pinned by
`test_dict_input_maps_to_key_prefixed_paths`. A list, and a dict held in a configurable's SLOT or assigned
after construction, wrote a bracket instead: `items[0]`, `kwargs[source]`. The slot-dict branch had no test
of its spelling at all.

The bracket form was not merely inconsistent. This project has ONE path grammar
(`resolver._parse_path_segments`), and under it the two spellings do not mean the same thing:

* `items.0` and `items[0]` are **equivalent** — an all-digit bareword is tokenized as an index, the same
  disambiguation the bracket form gets.
* `kwargs[source]`, with a non-numeric name in brackets, is an **index reference**: "resolve a variable named
  `source` in the walking context and step by its value". The walk means the literal dict key `source`,
  which is what `kwargs.source` tokenizes to.

So the walk emitted, for every dict it found in a slot, a path that the project's own resolver would read as
something else. And these paths are not display-only: a consuming CLI prints them as option names, and a
consuming experiment tracker logs them as parameter names.

**Decision.** All four branches spell a step the same way, as a dotted segment: `items.0`,
`kwargs.source`. The brackets are gone from the walk (they remain, untouched, in the reference grammar that
reads them — `${items[0]}` and `!ref:packs[idx].name` are unchanged).

This is the "one path grammar, one policy" rule applied to the walk's OUTPUT rather than only to its reader:
a path the walk reports is now a path the grammar reads back, and
`test_every_path_the_walk_produces_resolves_under_the_path_grammar` is what holds it there. It adds no
spelling and removes one, so it is the opposite of growing the utility into a language (the 2026-08-20
ruling): the walk stops using a form whose meaning it did not intend.

**Consequences.** A consumer that matched `[` in these paths sees a dotted segment now. Measured across this
workspace at the change: the liquifai config report (which renders each path as a `--option`) and its
completion suite pass unchanged — 856 tests, no test had pinned the bracket form — and one confluid test
pinned it and was updated. The downstream experiment tracker that derives a run's hyperparameters from this
walk now produces names an MLflow-backed server accepts as written, where a configuration holding one dict
used to cost the run its whole parameter set.

A dict key that itself contains a dot is now ambiguous in the reported path (`kwargs.a.b` for the key
`"a.b"`), exactly as a top-level dict key with a dot already was. The walk reports a path for reading and
addressing, not a round-trip encoding; a key needing exactness is addressed by the reference grammar, where
the bracket form still carries it.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **One path grammar, one policy:** `resolver._parse_path_segments` + `_walk_path_segments`. Never
  a fourth grammar or a second policy. A miss is `PATH_MISS`, never `None` (a found `null` is a
  hit); `_lookup_path` keeps the `None` contract for pass-6 aliasing and `$key`. An int segment
  steps into a dict (int key first, then the digit string).
- **The instance walk WRITES that grammar:** every container step `schema._walk_instance` reports is a
  dotted segment — `items.0`, `kwargs.source` — in all four branches (list, slot dict, post-construction
  dict, top-level dict), never a bracket. A bracket would not round-trip: `[0]` is equivalent to `.0`,
  but `[source]` is an index REFERENCE to a variable named `source`, which the walk never means. Change
  the branches together and keep the property pin. §34.
  (`tests/test_schema_from_instance.py::test_every_path_the_walk_produces_resolves_under_the_path_grammar`,
  `::test_a_list_item_is_a_numbered_SEGMENT_of_the_path`,
  `::test_a_dict_key_is_a_SEGMENT_of_the_path_wherever_the_dict_is_held`)

**Example.**

```python
@configurable
class WithDict:
    def __init__(self, kwargs: Dict[str, SimpleLeaf]) -> None:
        self.kwargs = kwargs

h = get_hierarchy_from_instance(WithDict(kwargs={"source": SimpleLeaf(x=7)}))
# "WithDict.kwargs.source.SimpleLeaf.x"      — was "WithDict.kwargs[source].SimpleLeaf.x"

h = get_hierarchy_from_instance(WithList(items=[SimpleLeaf(x=1)]))
# "WithList.items.0.SimpleLeaf.x"            — was "WithList.items[0].SimpleLeaf.x"
```

**What you may change.** Nothing about this is a precedence or resolution rule, so the spelling is open — but
change all four branches together, and keep the property test: whatever the walk writes must tokenize under
`_parse_path_segments`. What you may not do: reintroduce a bracket for a dict key (the grammar reads it as an
index reference), spell one branch differently from the others, or teach the resolver a second form to make a
new walk spelling resolvable.

## 35. A config's notes are read from its text, and a class's help from its source (2026-10-30)

**Context.** A command that runs a config (`recordstream run catalog.yaml`) shows its options in a tab-completion
listing and in `--help`. The settings the config's author put at the top of the file (`setup_datasets`,
`catalog_csv`, a `quick` scope) came out without help: PyYAML drops comments, so the author's documentation of them
never reached a reader, and the help of the class parameter each key feeds was only reachable by importing the class
— 2.7 s for one class of a consuming project, far too slow for a TAB.

**Decision.** `confluid.notes` reads both without building anything. `document_notes(path)` composes ONE file with
PyYAML (nodes with their lines, nothing constructed) and reads, from the text, the run of comment lines directly above
each top-level key (else the comment ending its line, carried on through the comment-only lines below it whose `#`
stands in the same column — those lines are never the next key's comment above it), the `(class, parameter)` each `!ref:<key>` feeds, and every
scope block with its comment. `source_param_docs(target)` finds the module's file with `importlib.util.find_spec`
(which imports the packages above it, never the module), parses it with `ast`, and reads the class's `Args:` block
with the same parser `parse_param_docs` uses, following a package's `from .module import Class` re-export by file.

It reads and reports; it adds no pass, no spelling and no resolution rule (the 2026-08-20 ruling): the loader never
sees a comment, and a key's notes change nothing about its value.

**Consequences.** Measured on the consuming project's catalog config: its four keys, its scope and the help of the
three classes it names, in 0.13 s. Limits, documented: base classes are not followed (an undocumented subclass has no
help), a registry name without its module (`!class:Builder`) has none, and a package whose `__init__` is heavy is
imported when it sits ABOVE the class's module (the re-export hop reads files and imports nothing).

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **A config's notes are a reading of its text, never of its value:** `notes.document_notes` composes one file
  (PyYAML nodes, nothing constructed) — a key's comment is the comment lines directly above it (a blank line or a
  section rule, `notes._RULE`, ends the run), else the one ending its line, carried on through the comment-only lines
  below whose `#` stands in its column (never the next key's comment above it); `source_param_docs` / `source_params` read
  a class's `Args:` and constructor parameters from its source by `find_spec` + `ast`, never importing the module,
  following a package's re-export by file. Never let a comment reach the document, and never import a class
  to answer its help there. §35. (`tests/test_notes.py`)

**Example.**

```python
notes = document_notes("run.yaml")   # folders: [] under "# The folders read." … runnable: … source_dirs: !ref:folders
notes.keys[0]   # KeyNote(name='folders', line=2, comment='The folders read.', feeds=(('shapes.Builder', 'source_dirs'),))
source_param_docs("shapes.Builder")["source_dirs"]   # its Args: help; shapes not imported
source_params("shapes.Builder")[1]   # SourceParam(name='count', annotation='int', default='0', switch=False)
```

`source_params` (added the same day, at the user's request: `--overwrite` was missing from a listing because no
config wrote it) reads the constructor's parameters the same way — `ast` over `__init__`, a default shown only when
it is a literal (`ast.literal_eval`), a yes/no parameter known by its `bool` annotation or default.

**What you may change.** Which comment lines belong to a key (a comment block shared by the keys below it) is
presentation and open; keep it a reading of the text, never a value that reaches the document.

**Amendment (2026-10-30): a section rule ends the run.** A config grouped under `# -- Knobs -----…` gave its first
key that rule as its help, and the comment ending the key's own line was lost. A comment line holding four or more of
one rule character (`-`, `=`, `*`, `~`, `_`) in a row now ends the run as a blank line does (`notes._RULE`): it heads
the keys below it. Prose dashes (`a -- b`, `---`) are fewer than four and stay text.

```yaml
# -- Knobs ------------------------------------------
fft_size: 30kHz    # the spectrogram's bins          → comment: "the spectrogram's bins"
```

**Amendment (2026-11-03): the keys under a plain mapping carry notes too.** A workflow keeps its settings in one block
(`standardize: {only: [], workers: auto}`, read by `only: !ref:standardize.only`), and the front end showed that block as
one row, helped by the docstring of whichever parameter read it first. `KeyNote.children` holds, for a top-level key whose
value is a plain mapping (no class, not a scope), the notes of the keys under it — comment, line, the parameters each
feeds (`!ref:standardize.only` is listed under `standardize` and under `standardize.only`) — recursively. It reads
the same text as before, constructs nothing and decides nothing: whether such a block is a group of knobs (a parameter
reads it) is the front end's (`liquifai.completion.config_help`). Pin: `tests/test_notes.py` (the plain-mapping group).

## 36. A dump can show a deferred slot's defaults — `dump(defaults=True)` (2026-10-30)

**Context.** A built object dumps every slot, so a run's resolved configuration lists each of its settings. A
deferred slot (`_partial_: true` — an optimizer the run builds with `params=model.parameters()`) stays a marker, and
a marker dumps only what it was given: the AdamW slot of a training config showed `lr`, `weight_decay`, `betas`,
`eps` and none of AdamW's other six parameters, which the run nevertheless uses.

**Decision.** An opt-in `defaults=True` (user choice 2026-10-30, of: an option of confluid's dump, used by the app
framework / the app framework reading confluid's internals itself). The `Target` representer — and the
non-`@configurable` built-object branch, which dumps its captured arguments — appends each `keyword` slot of the
target (`slots()`, the one enumeration; a string target through `registry.resolve_class`, non-strict) that the body
does not state and that has a default a document can spell (`_spellable_default`), in signature order, a tuple as a
list. It happens at emission: the marker is never mutated, so a dump of a document a run still holds cannot change
that run.

Rejected: filling the markers before the dump (a shared marker would carry the defaults into the run, where an
explicit key no longer lets a later broadcast reach it); spelling every default (a sentinel object or a function
would dump as a placeholder or a reference, which is not the signature's default — reloaded, it is a different
value); defaults on by default (a dump records what was configured; `hydraide`'s emitted document stays the
author's).

**Consequences.**

- A reloaded dump states the defaults as keys; they are the values the signature holds, so the build is the same.
- A target that resolves to nothing adds nothing, silently: the marker is dumped as given.
- A default the document cannot spell is left out, so the dump is complete only up to those.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **`dump(defaults=True)` (user choice 2026-10-30)** adds, to a marker or a non-`@configurable` built object, each
  `keyword` slot it does not state that has a default a document can spell (`dumper._spellable_default`; a tuple as a
  list), after the stated ones, read through `slots()` of the target `registry.resolve_class` finds (non-strict;
  nothing resolved, nothing added). Emission-time only — the marker is never mutated — and off by default; `hydraide`
  never passes it. §36. (`tests/test_dump_defaults.py`)

**Example.**

```python
dump({"optimizer": PartialClass(DemoOptimizer, lr=0.01)}, defaults=True)
# optimizer: {_target_: DemoOptimizer, _partial_: true, lr: 0.01, momentum: 0.9}
```

**What you may change.** Widen `_spellable_default` to a type the dumper spells faithfully (a `Path`, an `Enum`) with a
round-trip test. Do not mutate the marker, do not add a default without one in the signature, and do not turn the
option on for `hydraide`.

## 37. Go to definition reads the config's text and the classes' source; the registry only on request (2026-10-31)

**Context.** A config names its classes (`!class:pkg.mod.Net`, `_target_: …`), the files it includes and the modules
it imports, and a reader wants to jump to each one from the editor. The answer must come at the speed of a click,
for an unsaved buffer, and match what `load()` would read. Importing the classes is too slow: in a large
environment, importing every `confluid.configurables` entry point took 73 s and pulls in torch, and asking
`importlib.util.find_spec` for one module imports the packages above it (1.7 s and 2 300 modules for one module of a
consuming project).

**Decision.** `confluid.locate` reads the text and the source files. PyYAML composes the buffer (nodes with their
marks, nothing constructed); a text it cannot compose still gives the marker tags scanned before the error. A dotted
target is looked up in source without importing anything: the top-level package is asked of every finder on
`sys.meta_path` (so editable installs are found) and pooled with every `<sys.path entry>/<name>` folder (what
`pkgutil.extend_path` adds), each further part is a `.py` file or a folder there, and `ast` finds the `class` / `def`
(else the assignment) — following `from .x import Name`, `from .x import *` and a lazy-export table (a dict literal
naming the module, beside a `__getattr__`) up to four hops. An include goes through `resolve_config_path` with the
including file's folder as `base_dir` and its project (the nearest `pyproject.toml`) as the working folder — the one
search resolver, never a copy. A registry name is `deferred`: `resolve_target` imports the entry points once per
process, then asks `resolve_class(strict=True)`. Columns are UTF-16 code units, the editor's.

The editor talks to a long-lived `python -m confluid.locate --serve` (one JSON request per line): the registry's
import is paid once per window, and the Python side reuses confluid's own include rules. The protocol writes on a
duplicate of file descriptor 1, and fd 1 itself is pointed at stderr, so a package that prints while it is imported
cannot corrupt an answer.

**Consequences.** Measured over every YAML file of the workspace this was built in: 1 698 of 1 917 class mentions
found from source (14 s for all of them, 0.2 s for one file); the other 219 are registry names and classes made at
run time (`matrainer.TensorBoardTracker`, through entry-point discovery), found on click. A source-reading answer can
differ from the import's where a module rebinds a name at run time; the reading prefers a `class` or `def` over a
later assignment that rewraps it (`Model = register(Model)`).

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **Go to definition (`confluid.locate`) imports nothing on its `locate` path (user request 2026-10-31):** a dotted
  target is found by walking `sys.meta_path`'s finders plus every `<sys.path entry>/<top>` folder and reading files
  with `ast`, never `find_spec` of a submodule (that imports its parents); an include goes through
  `resolve_config_path` (the one search resolver) with the including file's folder and its project as the working
  folder. Only `resolve_target` imports — the entry points once per process, then `resolve_class(strict=True)`.
  A string value that STARTS with `pkg://` is a config link under any key, and a `config:` string ending
  `.yaml`/`.yml` is the config another run reads: the same resolver with no `base_dir`, since that run starts from the
  project folder and never sees the file naming it; both are reported as kind `include`, so the extension is
  unchanged. `--serve` writes its answers on a duplicate of fd 1 and points fd 1 at stderr. The VS Code client is
  `editors/vscode/` (`npm test`; `npm run test:vscode` runs inside an installed VS Code).
  (`tests/test_locate.py::test_a_dotted_class_is_found_in_its_source_without_importing_it`,
  `::test_the_served_process_keeps_stdout_for_the_protocol`,
  `::test_a_package_reference_is_a_link_whatever_key_holds_it`,
  `::test_a_package_reference_that_is_not_the_whole_value_is_no_link`,
  `::test_a_config_path_is_found_where_the_run_it_starts_reads_it`,
  `::test_a_config_value_that_names_no_file_is_no_mention`)

**Example.**

```python
locate("m: !class:confluid.loader.load\nt: !partial:Trainer\n", "config/run.yaml")
# [Mention(kind='class', text='confluid.loader.load', line=0, start=10, stop=30,
#          target=Location(path='.../confluid/loader.py', line=1268), deferred=False),
#  Mention(kind='class', text='Trainer', line=1, start=12, stop=19, target=None, deferred=True)]
```

**Amendment (2026-11-02) — a `pkg://` value links under any key; a `config:` path is the run's own include.** The first
reading linked only the entries of `include:`, so a workflow whose steps name the configs they run
(`config: pkg://my-project/config/train.yaml`) had nothing to click. Two rules were added, both on the text reading,
neither with a lookup of its own:

- A plain or quoted string scalar that STARTS with `pkg://` is a config file whatever key or list holds it. The
  whole value must be the reference: `hint: run pkg://…` is text, a comment and a mapping key are not read, a
  tagged value (`!custom pkg://…`) is not a string. The prefix is the `pkg://` grammar of §33, so no key name is
  listed. Resolution is `resolve_package_reference`, the include's.
- A string value of the key `config` ending `.yaml` or `.yml` (confluid's own mark of a file name, §20) is the
  config another run reads. That run starts from the project folder and sees only the working folder, its
  `config/` and the XDG folders — the same `resolve_config_path` with no `base_dir`, so a file beside the one
  naming it is NOT found. It is reported as an `include` (`_RUN_KEYS` are internal kind `run`), so the editor
  protocol and the extension are unchanged.

Measured over the workspace this was built in: 80 `pkg://` values outside `include:` linked, none unresolved, no
file unreadable; no `config:` path outside a `pkg://` reference exists there yet. Rejected: linking every string that
exists as a file (probes the disk for every scalar of every document), and a list of keys wider than `config` (a key
name says nothing about its value; add one to `_RUN_KEYS` with its test).

```python
locate("steps:\n  - config: pkg://my-dist/config/a.yaml\n  - config: config/b.yaml\n", "p/config/run.yaml")
# [Mention(kind='include', text='pkg://my-dist/config/a.yaml', line=1, start=12, stop=39, target=..., deferred=False),
#  Mention(kind='include', text='config/b.yaml', line=2, start=12, stop=25, target=..., deferred=False)]
# each target is the file when it exists, else None
```

**What you may change.** More import shapes for the source reading (a `TYPE_CHECKING` block, an `import pkg.mod as
Name`), each with a test that it imports nothing; another key whose value names the config another run reads
(`_RUN_KEYS`). Do not import a module on the `locate` path, and do not give the include lookup an order of its own.

**Amendment (2026-11-03): ask for the kinds you read.** A front end that names each include as the file writes it
(liquifai's `options of <include>` groups) called `locate` for a whole file and kept the includes: every `!class:` of
the file had its definition found — a module located, its source parsed — only to be dropped. `locate(text, path,
kinds=("include",))` looks up the kinds asked for and skips the rest (a `config:` path counts as an include, as in the
result); None is every kind. Measured on a four-run workflow's listing: 0.1 s of 0.2 s. Pin: `tests/test_locate.py`
(`test_only_the_kinds_asked_for_are_looked_up`).

## 38. A dump's key is the dumper's own document, one step before the text (2026-11-29)

**Context.** A consumer names what it keeps by a hash of an object's dump, and has to know before every use whether
the object is still what it was: a setting may have been changed on the built object. It dumped the object each time
and compared the text. Measured: 72 µs for an object of four settings and 273 µs for a list of five, and under the
profiler 88% of a dump was PyYAML's serializer and emitter, turning the represented document into a text that was
then only compared.

**Decision.** `dump_key(obj, qualified=False)` returns that represented document as nested tuples (each node's tag,
value and style; a node reached twice as a back-reference) and never serializes it. `dump()` and `dump_key()` share
`dumper._prepared` (the dumper class with its representers, and the object as it is handed over) and
`_DUMP_OPTIONS`, so a rule of the dump cannot reach one and miss the other. Two equal keys mean the same text: the
text is written from the node tree, from which nodes are met twice and from the dumper's options, and the key holds
the first two while the third is shared.

**What was weighed.** Walking the in-memory marker document (`to_markers`) and comparing that: five to nine times
faster again (2.8 µs against 26 µs for one small object), but a second reading of an object beside the dumper's. It
read one list held in two slots and two equal lists as the same, where the text differs by an anchor, and it does not
see a registered spelling, which decides the text of its type. A consumer that names data by the answer cannot take a
reading that may differ from the text. The C emitter of libyaml: the text is a hash's input, and two emitters need not
agree byte for byte.

**Consequences.** Measured on 2026-11-29: 23 µs for the object of four settings, 67 µs for the list of five. About
10 µs of every key is building the dumper class and its representers, as `dump()` does on every call. A key is not
text: it is not the same between two versions of confluid or of PyYAML, so nothing lasting is named by it. The
guarantee runs one way — equal keys, equal text; two different keys were two different texts in every case tried
(`tests/test_dump_key.py`), and a caller that must know compares the texts.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- **`dump_key()` is the dumper's own represented document, never a second reading of the object.** It and `dump()`
  share `dumper._prepared` and `_DUMP_OPTIONS`; `_node_key` turns the node tree into tuples, a node met twice into a
  back-reference. Two equal keys mean the same text. Never build a key from `to_markers` or from attributes (measured:
  that read one list in two slots and two equal lists as the same, and misses a registered spelling), and never hand
  out a key as a name that lasts — it is not text. §38. (`tests/test_dump_key.py`)

**Example.**

```python
key = dump_key(step, qualified=True)
step.taps = 63
dump_key(step, qualified=True) != key          # True, and dump() would write another text
```

**What you may change.** How a key is made faster, behind the same function (a dumper class kept between calls).
Not its source: a key stays the dumper's own represented document, never a second walk of the object.

## 39. An advertised schema writes a definition out once (2026-11-29)

**Context.** `sanitize_schema` removes `$ref` / `$defs`, which strict function-calling APIs refuse, by inlining. It
inlined a definition in full at EVERY reference. A definition is then multiplied by its uses, and by the uses of
whatever holds it, at every level of nesting. Measured on a real tool schema that offers a choice among some 300
configs, with references nested 13 deep and one definition referenced 48 times: 2.9 MB as built (1236 definitions)
became 77 MB, in 322 s — on every listing of the tools, so a client gave up before it had the list. The same listing
had taken seconds while the registry behind that choice was smaller: the cost grew with the registry, not with a
change of code.

**Decision.** A definition referenced more than once is written out in full where it first appears, and each later
appearance is a stand-in: `{"type": "object", "title": <name>, "description": "<name>: written out in full where it
first appears in this schema"}`. The full write-out carries the same `title`. The name is the definition's key in
`$defs`, never its title: two classes named alike in two modules share a title, and pydantic gives them two keys.
A stand-in keeps what its own slot says (a description, with the note after it; a default). A definition referenced
once is inlined exactly as before and is not retitled.

**Consequences.** The advertised schema's size follows what the schema defines: the measured one is 2.9 MB in 0.3 s.
A schema that repeats no definition is unchanged byte for byte, so small tool schemas see nothing. A reader that
needs a repeated definition's fields in a later slot has to look them up under its name in the same schema; a client
that validates a call against the advertised schema accepts any object there, and the server still validates against
the full model. Which appearance is the first is the order the schema is walked in: its properties in order, depth
first. The schema is still as large as its definitions together: a choice among hundreds of configs stays megabytes,
and only its author can make that smaller.

**Held in the code.** The rules a change keeps, each with the test that pins it:

- `sanitize_schema` (`llm_schema.py`) is pure, stdlib-only, recurses subschema positions only, and
  rewrites the advertised schema, never server-side validation. (`tests/test_llm_schema.py`)
- **`sanitize_schema` writes a definition referenced more than once out ONCE** (§39): in full where it first
  appears, titled with its NAME in `$defs`, and a stand-in of that name at every later appearance
  (`_stand_in`: the slot's own description and default kept, the note after the description). Never inline a
  definition at every reference again — measured, one schema of 2.9 MB became 77 MB in 322 s — and never name
  a stand-in by the definition's title, which two definitions may share. A definition referenced once is
  inlined exactly as before (`_repeated` counts over what the schema reaches, each body read once), so a
  schema repeating none is unchanged byte for byte; pydantic's `allOf` wrapper around one `$ref` is read as
  that `$ref` with its siblings, so the name survives there too.
  (`tests/test_llm_schema.py::test_a_definition_used_twice_is_written_out_once`,
  `::test_the_written_size_follows_the_definitions_not_their_uses`,
  `::test_two_definitions_of_one_title_are_told_apart_by_their_names`,
  `::test_a_definition_used_once_is_written_exactly_as_before`,
  `::test_a_stand_in_keeps_its_name_under_the_allof_wrapper`)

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

**What you may change.** The stand-in's words, and what else a stand-in keeps of its slot. Not the rule that a
definition is written once, and not the name it is found by: a stand-in named by a title two definitions share points
at neither.

## 40. The schema mirror builds for every legal signature

*2026-12-04 — the rules below were written with each fix; this record gathers them.*

**Context.** `to_pydantic(cls)` mirrors a constructor as a pydantic model: validation reads it at construction, and
a form or a tool schema is rendered from it. A constructor may legally take what pydantic cannot describe — a
callback, a tensor, a parameter named `_scale` or `model_config`, an iterator that may be consumed once. A mirror
that fails for one such parameter takes the whole class out of validation and out of every schema.

**Decision.** The mirror degrades the one parameter it cannot describe and keeps the rest. A leaf pydantic cannot
put in a JSON schema becomes `Any` or carries an empty schema; a name pydantic refuses as a field gets a mangled
field name with the real name as its alias; a kind whose contract permits a generator is not validated, since
validating would consume it.

**Consequences.**

- `to_pydantic` keeps `Field` constraints; an un-JSON-schemable leaf (`torch.Tensor`, numpy) or a
  generic whose origin is one becomes `Any`.
- One model per class across threads: lock-free `_MODEL_CACHE.get()`, build under an `RLock`
  (reentrant on purpose). Never back to a bare `lru_cache`; `to_pydantic.cache_clear` stays.
  (`tests/test_concurrency.py::test_concurrent_first_calls_to_to_pydantic_hand_out_ONE_model_class`)
- The mirror builds for every legal signature: abc `Callable` and a non-runtime-checkable
  `Protocol` → `Any`; any other unschemable leaf → `Annotated[T, WithJsonSchema({})]` (decided by
  `_json_schemable`); a leading-underscore or `BaseModel`-attribute name gets a mangled field name
  with the real name as alias, and `field_name_for` is the one reverse map. Never widen
  `_OPAQUE_TOP_MODULES` to fix a new type. A marker default publishes its plain form; one that is
  not JSON-clean is left out silently. (the N-numbered groups in `tests/test_pydantic_export.py`)
- Range marks on a container's outer annotation are relocated to its numeric elements
  (`_spread_range_marks_into_container`, through `Optional`/`Union`).
- `_ITER_TYPES_AS_ANY` holds lazily-validated kinds only (`Iterable`, `Iterator`, `Generator`, async
  twins); never add `Sequence`/`Mapping`/`Collection`/`Container`. Test: does its contract permit
  a generator? (`::test_a_validated_sequence_is_re_iterable_while_an_iterable_is_not`)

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
Not the direction: a parameter the mirror cannot describe never costs the class its model, and a kind that may be
a generator is never validated.

## 41. A dump writes every value, also one equal to its default

*2026-12-04 — the rules below were written with each fix; this record gathers them.*

**Context.** A dump is read as the record of a run and reloaded to rebuild its graph. A dump that left out the
values equal to their defaults would be shorter, and would change meaning whenever a default changed: the reloaded
graph would take the new default, and the record would no longer say what ran.

**Decision.** `dump()` writes every slot's value, constructor parameters and `__init__`-body slots alike, and names
each class as the registry does. `dump()` → `load()` rebuilds an identical graph.

**Consequences.**

- `dump()` → `load()` MUST rebuild an identical graph; every new feature gets a test that dumps and
  reloads.
- A target's name comes from the registry (`dumper._target_name`, both branches, `registry.key_for`
  first, dotted path fallback, a string verbatim). `dump(qualified=True)` uses the importable path
  except for `<locals>`/`__main__` classes; `hydraide` never passes it. (the F3 and qualified groups
  in `tests/test_dumper.py`)
- Body slots are dumped (owner-filtered, `dumper._dump_slots`), and every value is dumped even when
  it equals its default — never optimize to "only what differs". Accepted cost (user triage
  2026-09-26): a non-`@configurable` base's attribute stays settable, but only a value the document
  set during `load()` reaches the dump (via `__confluid_extra__`). A body slot rebinding the object's
  own method is not dumped. A `**kwargs` class's captured extras are emitted. A `None` is omitted
  only when the default is also `None`. (the body-slot and N1 groups in `tests/test_dumper.py`)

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

**What you may change.** How a value is spelled (record 23), and which defaults a marker's dump may add (record
36). Not the rule that a value equal to its default is written, nor the registry as the source of a class's name.

## 42. A source file rewritten after its import is refused by name (2026-12-03)

**Context.** The body slots of a class are read with `inspect.getsource`, which opens the file on disk at the line
the LOADED code was compiled from. A test run of a consuming project ran while three source files of an editable
install were rewritten: 19 tests failed with `does not build: TokenError: ('unterminated string literal (detected
at line 73)', (73, 66))`, which names no file. The same stale read is quieter when the line lands elsewhere.
Measured with a three-line class rewritten after its import: lines ending inside a string raised `TokenError`; lines
of other code, or a file now shorter than the constructor's line, gave NO body slots; another function landing on
the line gave THAT function's attributes as the constructor's slots.

**Decision.** `introspect._source_text` is the one read, for the scan and for `init_source_available`. Where the
function's file exists, its present text is parsed (once per version `linecache` holds) and must define a function
of the code object's name, inside classes of its names, starting on `co_firstlineno`; else `SourceChangedError`
names `file:line`. Whether the read itself raised is not what decides: a read that fails over a text still holding
the definition is "no source". Functions around the class are not compared, since a `global` declaration drops them
from a code object's name. A definition outside every class is accepted under the code object's bare name, since a
function patched onto a class takes the class's name there (measured: fastai's `@patch def __init__` on
`pandas.DataFrame` was refused without this). A lambda has no `def` to look for. A file that is gone stays "no
source".

Looking only at the text read was not enough: measured over three rewritten modules, constructors that landed on
ANOTHER class's `__init__` read as their own.

An EMPTY file has lost the definition although before Python 3.13 `linecache` answers no lines for it (measured:
3.12.13 `[]`, 3.13.14 `['\n']`); a file with content that cannot be decoded is "no source".

**Consequences.** A long-running process whose files changed says so and what to do, where it either failed with a
tokenizer's words or went on with settings it had read from other code. Nothing is reloaded or retried. Not seen: a
rewrite that leaves the same method of a same-named class (or a function of that name outside any class) starting on
the line, whatever it changed in the body or after it; the file is then read as it is. Every file holding a scanned
constructor is parsed once more. The error is not cached, so every read of a stale class raises again.

**Example.**

```python
scan_init_body(Run.__init__)   # runs.py edited above Run since the import
# SourceChangedError: …/runs.py:214: Run.__init__ is no longer there: the file changed after it was imported.
#                     Restart the process to load the file as it is now.
```

**What you may change.** The words of the message. Not the refusal itself: "no body slots" for a stale file drops
settings without a word.

## 43. Go to definition finds a class by name in its file as it reads now (2026-12-03)

**Context.** `resolve_target` (§37) asked `inspect` where a registered class or function is, and `inspect` answers
from the line recorded when the module was imported. The editor's helper lives for the whole window, so every edit
made after the first lookup is made under it. Measured on Python 3.13.14 against a running `--serve`, the class's
file edited between two requests: two lines added above, another class added above, or a docstring grown over the old
line gave a WRONG line (`LR = 0.1`, `class Callback:`); an old line that now closed a docstring gave `TokenError:
('EOF in multi-line string', (1, 1))`; a renamed class answered whatever now stood on the line; a file grown shorter
said "has no source file". Python 3.12 looks a CLASS up by name and a function by line.

**Decision.** `resolve_target` reads the file's current lines and finds the definition by name with `ast`
(`introspect.walk_definitions`, the walk §42 uses): a function by the name its code was compiled under
(`co_qualname`, so a reassigned `__qualname__` does not hide it), a class by `__qualname__`. The recorded line only
chooses between several definitions of one name. Names that are not as written: a `global` declaration drops the
functions around one; a function patched onto a class takes the class's name in its code object — accepted as a
function outside every class, and only where the file defines no such class, so a method taken out of its class never
answers a function that shares its name; a class renamed at run time, or given a `__module__` of another file, is
found through its own methods, whose code names the statement and file they were compiled in (only methods below the
recorded line, and all agreeing, so a borrowed method leads nowhere). A lambda has no name: its recorded line, while
that holds a `lambda`. A file that does not parse (half typed) answers only a header written exactly once in it. No
definition → no target, and the reason names both causes it cannot tell apart (the file changed, or the name was set
at run time); a class carrying no recorded line (before 3.13, or made without a `class` statement) reads "has no
source file".

The run-time names were found by comparing the new lookup with `inspect`'s over unchanged files: finding by name alone
lost factory-made classes renamed after their `class` statement (`torch`'s `OpaqueUnaryFn_sqrt`, `mlflow`'s artifact
sources), which `inspect` had placed.

Rejected: refusing as the constructor scan does (§42) and asking for a restart. A restart imports every entry point
again (73 s in the environment measured for §37), and going to a definition wants the file as it is, where reading a
constructor's body has to match the code that is loaded.

**Consequences.** An edit above, or a move within the file, is followed without a restart. Not followed: a definition
moved to ANOTHER file while the helper runs, and, of several definitions sharing one name, the one nearest the
recorded line is taken. Each lookup parses one file.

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
the removed-method pin still passing. Do not go back to the recorded line as the answer.
