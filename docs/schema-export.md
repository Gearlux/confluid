# Schema Export

Every `@configurable` class (or registered builder **function**) can describe
itself as a machine-readable schema — the same introspection that powers
confluid's own [constructor validation](validation.md), exposed for anything
that needs to *render* or *check* a configuration: a form generator, a tool
server advertising typed calls to an LLM, a config linter.

Everything on this page needs the pydantic extra:

```bash
pip install "confluid[pydantic]"
```

Without it, `to_pydantic` raises `ImportError` naming the extra, and the
[validation points](validation.md) degrade to `"off"` with one log line.

## `to_pydantic` — a validating model from the signature

```python
from typing import Annotated, Optional
from annotated_types import Interval
from confluid import configurable, to_pydantic

@configurable
class Trainer:
    """A trainer with documented, constrained knobs.

    Args:
        lr: Learning rate for the optimizer.
        epochs: How many passes over the training set.
    """
    def __init__(
        self,
        lr: Annotated[float, Interval(gt=0.0, le=1.0)] = 0.001,
        epochs: int = 10,
        device: Optional[str] = None,
    ) -> None: ...

Model = to_pydantic(Trainer)
Model(lr=0.01)          # validates
Model(lr=5.0)           # ValidationError — outside the declared (0, 1] range
Model.model_json_schema()["properties"]["lr"]["description"]
# "Learning rate for the optimizer."
```

What goes into the generated model:

- **Every constructor parameter** becomes a field, with its annotation, its
  default, and — when the docstring carries a Google-style `Args:` block — its
  description.
- **`__init__`-body slots** of the minimal-constructor pattern
  (`self.optimizer = PartialClass(...)`) surface as optional fields too, so a
  form can offer them ([Class Design](class-design.md)). Only body slots a
  `@configurable` class in the MRO declares become fields — a framework base's
  internals (`self.training`, `self.compiled`, …) never do.
- **Constraints ride along**: an `Annotated[..., Field(...)]` or
  `annotated_types` range mark reaches the JSON schema
  (`exclusiveMinimum` / `maximum` …) and is enforced at validation. A range
  mark on a `(min, max)` tuple container is applied per element.
- **Un-schemable leaf types never crash schema generation.** Tensors, arrays,
  exotic enums, `Callable` params (either spelling) and a non-runtime-checkable
  `Protocol` are coerced to `Any`. Any other plain class pydantic cannot
  JSON-schema (a helper class, `logging.Logger`, `TextIO` …) keeps its
  `isinstance` check at validation and gets an opaque `{}` schema — the config
  still validates, the schema still renders.
- **A range mark on an `Optional[(min, max)]` container** is applied per element
  exactly like the bare container (the zero-arg spelling of the same param).
- **Any legal parameter name is a field.** A name pydantic cannot take as a
  field — a leading underscore (`_seed`) or a `BaseModel` attribute name
  (`model_config`, `schema`, `copy` …) — is stored under a mangled field name
  (`seed_`, `model_config_`) with the real name as its **alias**, so
  `model_validate({"_seed": 3})` and the JSON schema still use the parameter's
  name. Consumers iterating `model_fields` see the mangled key; read `.alias`
  for the parameter name.
- The internal marker aliases (`Partial[T]`, `Mandatory[T]`, `NoBroadcast[T]`)
  are **stripped** — they shape engine behaviour, not the schema.
- **A class may contain itself.** A field naming its own class — a tree node's
  `children: Optional[List["Node"]]` — or two classes holding each other give
  a finite model: the schema's `$defs` hold the model once, with a `$ref` to
  itself, and a nested document validates at every depth. Every generated model
  lives in the module `confluid._models` (its `__module__`), where such a
  reference resolves.

`to_pydantic` accepts a plain **builder function** as well as a class — the
function's own signature is introspected, which is what lets a registered
factory surface in a picker exactly like a class does.

One metadata hook rides on the generated model, so a consumer needs no side
table: `confluid_class_of(Model)` names the origin class (the `_target_`
target to emit). Which fields stand for deferred slots is answered by the
class-side authority, `confluid.partial.partial_param_names(cls)` — spell
those `_partial_: true` when emitting YAML.

## `parse_param_docs` — the docstring on its own

```python
from confluid import parse_param_docs

parse_param_docs(Trainer)
# {"lr": "Learning rate for the optimizer.", "epochs": "How many passes ..."}
```

The same `Args:` extraction the field descriptions use, for consumers that
skip pydantic entirely (a `--help` renderer, a lightweight form). It reads
Google style (`name: help`, `name (type): help` — a parenthesized type may nest
parens on its line, and `*args:` / `**kwargs:` are entries of their own, stored
under the bare name) and NumPy style (an underlined `Parameters` section of
`name : type` lines — the type stays out of the help text). For a class the
lookup is MRO-wide, base first with subclass entries winning per key, and a
constructor docstring with no entries falls back to the class docstring's
block — a one-line `"""Build the trainer."""` no longer hides it. A body
slot assigned a LITERAL (`self.batch_size: int = 32`) also reports that literal
as its default in `get_hierarchy` listings; non-literal values stay unknown.

A slot whose DEFAULT is a marker (`optimizer: Partial[Adam] = Target(Adam,
lr=1e-3)` — the canonical deferred-slot spelling) publishes the plain-format
form as its JSON-schema default (`{"_target_": "Adam", "lr": 0.001}`), with no
serialization warning; a marker whose kwargs are not JSON-clean is excluded
silently.

## `validate_model` — re-check under a policy mode

`validate_model(instance, mode)` re-validates an already-constructed model
under a [validation-policy mode](validation.md) — `"strict"` raises,
`"warn"` logs without raising, `"off"` is a no-op. It exists for tool
servers that must surface warn-mode outcomes at their own entry point rather
than at model construction.

## `sanitize_schema` — the LLM-safe downgrade

Full JSON Schema uses `$ref`/`$defs`, `allOf`, rich `anyOf`, `const` — all
valid, and all rejected by the stricter function-calling schema dialects some
LLM APIs enforce. `sanitize_schema(schema)` rewrites a schema dict into the
common subset:

```python
from confluid import sanitize_schema

safe = sanitize_schema(Model.model_json_schema())
# $ref/$defs inlined; allOf flattened; Optional[str]'s anyOf collapsed to
# {"type": "string", "nullable": True}; const -> enum; unsupported keywords
# and exotic formats dropped; every object/array declares a type.
```

It is pure (no input mutation) and rewrites only the **advertised** schema —
server-side validation still runs against the full model.

### A definition used more than once is written out once

Inlining a definition at every reference multiplies it by its uses, and by the uses of whatever holds it:
a schema that offers a choice among a few hundred configs grows from megabytes to tens of megabytes. So a
definition referenced **more than once** is written out in full where it first appears, and every later
appearance is a stand-in:

```python
class Inner(BaseModel):
    x: int = 0

class Outer(BaseModel):
    left: Inner
    right: Inner

safe = sanitize_schema(Outer.model_json_schema())
safe["properties"]["left"]    # {"type": "object", "title": "Inner", "properties": {"x": {...}}}
safe["properties"]["right"]   # {"type": "object", "title": "Inner",
                               #  "description": "Inner: written out in full where it first appears in this schema"}
```

- The full write-out and its stand-ins carry the definition's **name in `$defs`** as their `title`. Two
  definitions may share a title (two classes named alike in two modules); their names never collide, so a
  reader finds the one a stand-in means.
- A stand-in keeps what its own slot says: a description stays, with the note after it, and so does a default.
- A definition referenced once is inlined exactly as before, untitled by this rule. A schema that repeats no
  definition comes out byte for byte as it did.
- A definition that reaches itself is still cut with the words
  `(recursive schema truncated for LLM compatibility)`.

## Related surfaces

- **Runnable contracts** — `@output` properties and `Mandatory[T]` inputs,
  read via `input_specs` / `output_specs`: [I/O Contract](io-contract.md).
- **Where the schema also runs** — the constructor / YAML / tool-entry
  validation points and their strict/warn/off knobs: [Validation](validation.md).
- **Discovery** — enumerating which classes exist to generate schemas *for*:
  [Discovery](discovery.md) and [Extending the Discovery Surface](extending-discovery.md).

## Runnable example

[`examples/schema_export.py`](../examples/schema_export.py) drives one class
through the whole surface — generation, constraint enforcement, docstring
descriptions, origin metadata, and the sanitized downgrade — with
self-checking assertions.
