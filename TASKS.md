# confluid — backlog

Open work for this project. Cross-cutting / multi-project initiatives live in the
workspace root `TASKS.md`. Completed items are not archived here — git history is the record.

## Bugs

- [ ] **A `field(default_factory=...)` default reaches the schema mirror as the dataclass sentinel.** For
  `@configurable @dataclass class Holder: items: List[int] = field(default_factory=list)`,
  `to_pydantic(Holder).model_json_schema()` emits `PydanticJsonSchemaWarning: Default value <factory> is not JSON
  serializable` (the schema itself is right, without a default). Where: `confluid/pydantic_export.py`, the field
  default. Done: the mirror passes the factory as `default_factory`, no warning, and a test builds that schema with
  warnings as errors.
- [ ] **BC10 — a later root `'**'` rider loses to a node's own rider.** Repro:
  ```yaml
  t: !class:Trainer
    '**': {wd: 0.5}                  # t's own rider
    optimizer: !class:Opt {lr: 1.0}
  '**': {lr: 9.0}                    # written last, should win
  ```
  `optimizer.lr` is 1.0; without the `wd` line it is 9.0. The merger does the same with a root `'**': {lr: 1}`
  followed by `'**.lr': 2`. Where: `_emit_parent` in `confluid/broadcast.py` merges the two riders into one key, which
  keeps the first one's position. Done: riders carry a position per key (or stay one key per rider), `lr` is 9.0, and
  a test in `tests/test_document_order.py` holds it.
- [ ] **BC11 — a slot built in code is reached by `'**.lr'` only.** With `self.optimizer = PartialClass(Opt, lr=0.1)`
  in `Trainer.__init__`, `'**.lr': 9.0` gives 9.0, but `t.**.lr: 9.0` and `Opt: {lr: 9.0}` leave 0.1, against
  `docs/broadcasting.md` → "Deferred slots are configured, not skipped". Where: `root_pool` in `confluid/engine.py`
  holds root-level keys only. Done: the three spellings give 9.0 on `load()`, with a test; decide first whether
  `configure()` leaving 0.1 is deliberate.
- [ ] **A quoted marker string is refused without a `file:line`.** `optimizer: "!class:torch.optim.Adam"` raises a
  `ConfigurationError` that names no file or line: only Fluid markers carry a location (`loader._stamp_loc`), PyYAML
  discards a plain scalar's mark. Where: the refusal in `confluid/resolver.py`, whose docstring points at this entry.
  Done: the message names the location, or the limit is documented in `docs/errors.md` and the docstring's pointer
  removed.
- [ ] **Triage the open findings of the 2026-08-13 review.** The report is `git show 5055b92:BUGS-2026-08-13.md`;
  open, none S1: P3, P5, P6, P12, P13, P14, I2, I6, I8–I11, E5, E8–E10, C5, C6, C8–C12, each with a runnable example.
  Done: each is fixed, filed here as its own entry, or recorded as deliberate.
- [ ] **Triage the open findings of the 2026-08-22 review.** The report is `git show 5055b92:BUGS-2026-08-22.md`;
  open, none S1 — the S2 ones: PA2–PA5, PA8, PA9, SR2–SR4, SR6, SR9, SR10, BC3–BC7, ENG-2–ENG-8, ENG-19, CD2–CD4,
  CD6–CD11, N2–N6, R1–R3; the S3 and S4 ones follow in the report. Done: as above, under the ruling of 2026-08-20 (a
  located refusal or a documented limit, never new precedence machinery).

## Design

- [ ] **`${IDENT}` — environment variable or config key.** A bare `${IDENT}` reads an ENVIRONMENT variable
  (`${env:IDENT}` is the explicit spelling; `${a.b}` is a config key). Reading the bare form as a config key would
  make the three spellings one grammar, and would silently change the meaning of an external config that still uses
  it. Where: `confluid/resolver.py`, `docs/interpolation.md`. Done: decided before 1.0; if flipped, a breaking minor
  release with its CHANGELOG entry.
- [ ] **`confluid/env.py` hard-codes one workspace's convention** (`require=("DATA_ROOT",)`) inside a general
  library. Moving it out waits for a home for its notebook use (kept by the user, 2026-08-09). Done: decided before
  1.0 where it goes.

## Features

- [ ] **`hydraide check` — both-spellings identity.** `check` verifies idempotence only. Decide whether it also
  verifies `emit(tag form) == emit(plain form)` for a file. Where: `confluid/hydraide.py`, `confluid/cli.py`.
- [ ] **Hand-written `_target_` in shipped YAML.** Decide whether `confluid.example.yaml` keeps the reserved-key
  spelling on purpose (it documents it); any other hand-written file goes through `confluid.spelling.convert_file`.
- [ ] **The guides' prose names concepts by their reserved-key spelling** (`docs/targets.md`,
  `docs/broadcasting.md`). Done: the prose uses the tag spelling, the reserved key only where the machine form is
  the subject.
- [ ] **`AppliedKey.loc` — a `file:line` for each contestant** (low priority). `explain(key)` reports document ORDER;
  it cannot say WHERE, since a bare `lr: 0.9` carries no location. Where: a location side-table built in
  `loader.map_constructor` and carried through `_splice_includes` and `deep_merge`, which reorder keys. Done:
  `AppliedKey` carries a location for bare keys — worth doing only if reading the order proves not enough.
- [ ] **A checkpoint-path `@output`** (low priority). An `@output` can only name a value its object keeps; the
  consuming trainer does not keep its checkpoint folder on `self`. Done on confluid's side: nothing until it does.

## Cleanup

- [ ] **The recursive walkers share no node-kind dispatch.** Each walker over dict · list · `Fluid.kwargs` ·
  `ScopeBlock.contents` (`merger`, `engine`, `loader`, `resolver`, `scopes`, `configurator`, `dumper`, `hydraide`,
  `validation`, `tune_marker`) has its own branch ladder; `AGENTS.md` → "Scopes" holds three of them to one rule by
  hand. Done: one shared dispatcher, so a new node kind is added in one place.
- [ ] **`docs/performance.md` reports throughput, not the shape of the cost.** `_scan_view` walks the whole visible
  view per marker, so cost grows with document WIDTH. Done: the page says so, and `examples/performance.py` measures
  a wide document.
- [ ] **`RATIONALE.md`'s comparison table has no OmegaConf, Fiddle, jsonargparse or pydantic-settings rows;** its
  prose names two of them. Done: the rows are there.
