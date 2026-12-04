import inspect
import io
import types
from copy import copy
from typing import Any, Callable, Dict, List, Optional, Set, Tuple

import yaml
from loggair import get_logger

from confluid.exceptions import ConfigurableDefinitionError
from confluid.introspect import NO_DEFAULT, Slot, slots
from confluid.keys import PARTIAL_KEY, REF_KEY, TARGET_KEY
from confluid.registry import get_registry, resolve_class

#: The slot kinds the dumper walks — the signature, minus the variadics. A ``*args``
#: name can never be passed by keyword and a ``**kwargs`` name is never a declared
#: slot, so neither belongs in a dumped config: a ``kwargs: {...}`` line never
#: round-tripped anyway (on reload the ctor filter passes it INSIDE the catchall as
#: a literal ``"kwargs"`` key, doubly nested).
#:
#: BODY SLOTS are IN (F2, 2026-08-15). ``dump()`` used to model the constructor
#: alone, on the theory that post-init attributes ride ``__confluid_extra__`` —
#: but that list is populated by ``engine._apply_post_init_attrs``, i.e. only for
#: names a CONFIG KEY landed on during load. A slot the class's own ``__init__``
#: assigned, or that ``configure()`` set afterwards, was in neither place and
#: vanished from the document: `self.epochs = 1` configured to 50 dumped as bare
#: ``_target_: BodyHost`` and reloaded as 1. That contradicts the round-trip rule
#: for a slot every OTHER surface treats as first-class — ``configure()`` sets it,
#: ``to_pydantic`` types it, the accept-list admits it.
#:
#: The two mechanisms are complementary and both stay: this projection covers
#: DECLARED slots, ``__confluid_extra__`` covers names nothing declares (a key
#: setattr'd onto a ``**kwargs`` class).
_DUMP_KINDS = frozenset({"keyword", "positional_only", "body_slot"})

#: How every dump is laid out: block style, keys in the order they were given. ``dump()`` hands them to the writer
#: and ``dump_key()`` to the dumper it builds, so a key stands for exactly the text.
_DUMP_OPTIONS: Dict[str, Any] = {"default_flow_style": False, "sort_keys": False}


def _dump_slots(cls: type) -> List[Slot]:
    """The slots an object of ``cls`` dumps: ``_DUMP_KINDS``, and a body slot only when
    a ``@configurable`` class declared it.

    The OWNER filter is the one ``to_pydantic`` and ``get_hierarchy`` apply. ``slots()``
    walks the WHOLE MRO because the accept-list wants a framework base's
    ``self.compiled`` (a bare key may still set it); a DOCUMENT must not carry it — a
    ``keras.Model`` subclass dumped eight internals plus a placeholder that reloaded
    ``call_signature_parameters`` as an EMPTY list, and every Lightning module dumped
    ``prepare_data_per_node`` (review 2026-08-22 N1). Accepted cost (triage 2026-09-26):
    a value a config set on such a base attribute is not recorded, so a reload
    restores the base's own value. Shared by the representer and the discovery walk
    so emission and discovery cannot disagree.
    """
    return [
        s
        for s in slots(cls)
        if s.kind in _DUMP_KINDS and (s.kind != "body_slot" or getattr(s.owner, "__confluid_configurable__", False))
    ]


class CompactDumper(yaml.SafeDumper):
    """Custom YAML dumper with !class tag support."""

    pass


def _represent_callable(dumper: yaml.SafeDumper, data: Any) -> Any:
    """Emit a module-level function/builtin as the plain string ``${ref:module.qualname}``.

    The resolver's ``resolve_reference_path`` resolves this back to the live
    object via ``importlib.import_module`` + ``getattr``, so dump/load
    round-trips hold as long as the symbol stays importable at the same
    dotted path.

    It was a ``!ref`` TAG until 2026-08-11, which made a dumped document unreadable
    by ``yaml.safe_load`` — the one property the plain format exists to give — for
    any config carrying a function-valued param (a ``collate_fn`` is the common one).
    The interpolation spelling is the plain-YAML spelling of a whole-value reference,
    so a dump stays ordinary YAML.
    """
    module = getattr(data, "__module__", None)
    qualname = getattr(data, "__qualname__", None) or getattr(data, "__name__", None)
    if not module or not qualname or "<" in qualname:
        # Lambdas, closures, and anything anonymous can't be referenced —
        # fall back to the default "cannot represent" error.
        raise yaml.representer.RepresenterError(
            f"cannot represent callable {data!r} — no resolvable dotted import path"
        )
    return dumper.represent_str(f"${{ref:{module}.{qualname}}}")


logger = get_logger("confluid.dumper")

#: Once-per-type loudness for the placeholder below — a dump may hold thousands of one shape.
_OPAQUE_WARNED: set = set()

#: Registered document spellings for third-party VALUE types — the extension point
#: behind the built-in faithful spellings in :func:`_represent_opaque`. Keyed by
#: type, consulted along ``type(value).__mro__`` (exact class first). Process-global
#: like the class registry; see :func:`register_dump_spelling`.
_DUMP_SPELLINGS: Dict[type, Callable[[Any], Any]] = {}


def register_dump_spelling(cls: type, spell: Callable[[Any], Any]) -> None:
    """Register the document SPELLING of a third-party value type.

    ``spell(value)`` returns the value's document form — a
    :class:`~confluid.fluid.Target` marker (rebuilt by the ordinary load
    machinery, so the round trip needs no load-side change) or a plain
    YAML-clean value — or ``None`` to DECLINE, keeping the bare
    ``{_target_: <module.qualname>}`` placeholder and its once-per-type warning
    (a recipe declines when the value is faithful only up to a point, e.g. a
    tensor above a size cap).

    This generalizes the built-in faithful spellings (a PathLike dumps as its
    string, an Enum as its value, a numpy scalar as ``.item()``): those stay
    hardcoded and WIN over a registered spelling. The lookup walks the value's
    MRO, exact class first, so a subclass (``nn.Parameter``) hits its base's
    recipe unless it registers its own. The in-memory document
    (:func:`to_markers` / ``configure()``) is deliberately NOT affected — live
    values stay live there, because identity is what ``configure()`` maps
    settled values back onto.
    """
    if not isinstance(cls, type):
        raise ConfigurableDefinitionError(f"register_dump_spelling: {cls!r} is not a type — register the value's CLASS")
    if not callable(spell):
        raise ConfigurableDefinitionError(
            f"register_dump_spelling: {spell!r} is not callable — pass spell(value) -> document form"
        )
    _DUMP_SPELLINGS[cls] = spell


def _represent_opaque(dumper: yaml.SafeDumper, data: Any) -> Any:
    """Fallback: emit a bare ``{_target_: <module.qualname>}`` marker mapping.

    Used for objects that aren't ``@configurable`` and have no registered
    representer (e.g. a training framework auto-injecting a progress bar into
    its callback list). Not round-trippable — the marker carries no kwargs —
    but lets ``dump()`` complete with informational placeholders instead of
    aborting on the first opaque object.

    A ``!class:<name>`` scalar tag until 2026-08-11, for the reason above it:
    a tag anywhere in the document costs the whole file its plain-YAML
    readability. The reserved-key mapping says the same thing and parses.
    """
    import enum as _enum
    import os as _os

    if isinstance(data, _os.PathLike):
        # A Path's document spelling is its string — every constructor that took a
        # path string re-creates the Path on reload. The bare placeholder reloaded as
        # `PosixPath('.')`, silently pointing a sink at the launch directory
        # (review 2026-08-19 CD9).
        return dumper.represent_str(_os.fspath(data))
    if isinstance(data, _enum.Enum):
        # An Enum member's document spelling is its VALUE — a pydantic-validated
        # constructor coerces it back on reload; the placeholder raised on reload.
        return dumper.represent_data(data.value)
    if hasattr(data, "item") and type(data).__module__.split(".", 1)[0] == "numpy" and getattr(data, "ndim", None) == 0:
        # A numpy SCALAR dumps as the Python scalar it wraps (`np.float32(1.5)`
        # reloaded as `np.float32(0.0)` through the placeholder).
        return dumper.represent_data(data.item())
    for base in type(data).__mro__:
        spell = _DUMP_SPELLINGS.get(base)
        if spell is None:
            continue
        spelled = spell(data)
        if spelled is not None:
            # A Target renders through the registered Fluid representer; a plain
            # value through its own — either way the document reloads faithfully.
            return dumper.represent_data(spelled)
        break  # the recipe DECLINED this value — the placeholder below says so, loudly
    if is_dumpable_object(data):
        # A stamped instance that ESCAPED the discovery pre-walk — it surfaced only
        # DURING serialization (inside a registered spelling's marker, or inside an
        # opaque container the walk cannot see through). The dumper knows this class;
        # degrading it to the placeholder below would lose kwargs it can reconstruct.
        return _represent_object(dumper, data)
    cls = data.__class__
    name = f"{cls.__module__}.{cls.__qualname__}"
    # Not reconstructible: the placeholder keeps the dump COMPLETE, but it used to be
    # silent — and a bare `{_target_: X}` reloads DEFAULT-constructed, which is a lie
    # about the run (CD9). Say so, once per type.
    if cls not in _OPAQUE_WARNED:
        _OPAQUE_WARNED.add(cls)
        logger.warning(
            f"dump: a live {name} has no reconstructible document spelling — emitted as a bare "
            f"{{_target_: {name}}} placeholder, which reloads DEFAULT-constructed. Register the "
            f"class (or mark it @configurable) for a faithful round trip."
        )
    return dumper.represent_dict({TARGET_KEY: name})


def _target_name(target: Any, qualified: bool = False) -> str:
    """A marker target's dumpable spelling.

    The REGISTRY answers first, exactly as it does for a live instance a few
    lines below — its public key is the bare name while unique and the dotted key
    once a namesake claims it, so the emitted name re-resolves to THIS target.
    Bypassing it (a raw ``module.qualname``) made two targets undumpable, and both
    failed loudly on reload rather than resolving to something wrong (F3):

    * a class built by a FACTORY carries ``<locals>`` in its qualname, which the
      registry strips for its key and a dotted path keeps —
      ``__main__._make.<locals>.Widget`` resolves to nothing;
    * a registered FUNCTION is not a ``type``, so it fell through to ``str()`` and
      emitted ``<function build at 0x108420fe0>``. A memory address in a dumped
      artifact is not merely unreloadable — it makes two dumps of the SAME object
      differ, so the document cannot be compared or committed.

    A target with no registry key (an unregistered class) keeps the dotted path:
    still importable, and the best spelling available. A target that is already a
    STRING is the spelling the document used and passes through verbatim.
    """
    if isinstance(target, str):
        return target
    if qualified:
        path = _importable_path(target)
        if path:
            return path
    key = get_registry().key_for(target)
    if key:
        return key
    module, qualname = getattr(target, "__module__", None), getattr(target, "__qualname__", None)
    if module and qualname:
        return f"{module}.{qualname}"
    return str(target)


def _importable_path(target: Any) -> Optional[str]:
    """``module.qualname`` when that dotted path genuinely IMPORTS to ``target`` — else ``None``.

    Two shapes are excluded because their path names nothing useful: a factory-built
    class carries ``<locals>``, and ``__main__.X`` names whatever module the READING
    process happens to run. Both fall back to the registry key, today's spelling.
    """
    module = getattr(target, "__module__", None)
    qualname = getattr(target, "__qualname__", None)
    if module and qualname and "<" not in qualname and module != "__main__":
        return f"{module}.{qualname}"
    return None


def _represent_object(dumper: yaml.SafeDumper, data: Any) -> Any:
    """Represent @configurable objects and Fluid citizens as YAML tags."""
    from confluid.fluid import Reference, Target

    # A dump emits the PLAIN-YAML spelling, so the artifact a run archives is
    # readable by anything — `yaml.safe_load`, `yq`, a diff viewer — and not only
    # by confluid. Reload fidelity is unchanged: both spellings parse to the same
    # markers (docs/plain-format.md, architecture record 11).

    qualified = getattr(dumper, "_confluid_qualified", False)

    if isinstance(data, Reference):
        return dumper.represent_mapping("tag:yaml.org,2002:map", {REF_KEY: data.target, **data.kwargs})

    if isinstance(data, Target):
        # ``_partial_`` is emitted only when true — ``false`` is the default and
        # restating it is noise in an archived config.
        body: dict[str, Any] = {TARGET_KEY: _target_name(data.target, qualified=qualified)}
        if data.partial:
            body[PARTIAL_KEY] = True
        body.update(data.kwargs)
        if getattr(dumper, "_confluid_defaults", False):
            body.update(_unstated_defaults(data.target, body))
        return dumper.represent_mapping("tag:yaml.org,2002:map", body)

    # A registered dump spelling is THE document spelling of its type — it wins
    # over the generic reconstruction below even for a discovered/registered
    # instance, because a spelling exists precisely where the generic slot walk
    # gets the type wrong (a ``**kwargs`` base whose body slots the constructor
    # chain refuses back). Consulted AFTER the Fluid branches: markers are
    # already document form and never respelled.
    for _base in type(data).__mro__:
        _spell = _DUMP_SPELLINGS.get(_base)
        if _spell is None:
            continue
        _spelled = _spell(data)
        if _spelled is not None:
            return dumper.represent_data(_spelled)
        break  # declined — fall through to the generic reconstruction

    # Objects materialized via Confluid but not @configurable — use stored origin metadata
    if hasattr(data, "__confluid_class__") and not hasattr(data.__class__, "__confluid_configurable__"):
        # The ONE naming rule (F3): the registry's key first, the dotted path as the
        # fallback. This branch carried its own inline copy, and for a registered
        # FUNCTION target it fell through to str() — a memory address in the artifact
        # (`_target_: <function build_widget at 0x…>`, review 2026-08-19 CD12).
        cls_name = _target_name(data.__confluid_class__, qualified=qualified)
        captured = {TARGET_KEY: cls_name, **getattr(data, "__confluid_kwargs__", {})}
        if getattr(dumper, "_confluid_defaults", False):
            captured.update(_unstated_defaults(data.__confluid_class__, captured))
        return dumper.represent_mapping("tag:yaml.org,2002:map", captured)

    # Live @configurable instance → dump with () to indicate instant construction on reload.
    # The registry answers with the PUBLIC key — the bare name while it is unambiguous, the
    # dotted key once a second class claims that name — so the emitted tag re-resolves to
    # THIS class rather than to whichever namesake happens to win a bare lookup. Asking the
    # registry (rather than reading a stamped attribute) is what keeps that correct: a name
    # becomes ambiguous at the second registration, when this class is already stamped.
    cls_name = (
        (_importable_path(data.__class__) if qualified else None)
        or get_registry().key_for(data.__class__)
        or getattr(data, "__confluid_name__", data.__class__.__name__)
    )
    kwargs = {p: _class_value_spelling(v, qualified=qualified) for p, v in dumpable_kwargs(data).items()}
    return dumper.represent_mapping("tag:yaml.org,2002:map", {TARGET_KEY: cls_name, **kwargs})


def _spellable_default(value: Any) -> bool:
    """Can a document write ``value`` as itself? ``None``, a bool, a number, a string, or a list / tuple / str-keyed
    mapping of those. Anything else — a sentinel object, a function, an enum — would dump as a placeholder or a
    reference, which is not the default the signature holds, so :func:`_unstated_defaults` leaves it out."""
    if value is None or isinstance(value, (bool, int, float, str)):
        return True
    if isinstance(value, (list, tuple)):
        return all(_spellable_default(item) for item in value)
    if isinstance(value, dict):
        return all(isinstance(k, str) and _spellable_default(v) for k, v in value.items())
    return False


def _as_document_value(value: Any) -> Any:
    """A spellable default as the document writes it: a tuple becomes a list (YAML has no tuple)."""
    if isinstance(value, (list, tuple)):
        return [_as_document_value(item) for item in value]
    if isinstance(value, dict):
        return {k: _as_document_value(v) for k, v in value.items()}
    return value


def _unstated_defaults(target: Any, stated: Dict[str, Any]) -> Dict[str, Any]:
    """``dump(defaults=True)``: the signature parameters of ``target`` that ``stated`` does not write, each with its
    default, in signature order.

    Only ``keyword`` slots (``*args``, ``**kwargs`` and body slots are not a marker's arguments), only those with a
    default (one without — an optimizer's ``params`` — is the run's to pass), and only a default the document can
    spell (:func:`_spellable_default`). A target that resolves to nothing (``registry.resolve_class``, non-strict)
    adds nothing: the marker is dumped as given.
    """
    resolved = resolve_class(target) if isinstance(target, str) else target
    if resolved is None:
        return {}
    return {
        s.name: _as_document_value(s.default)
        for s in slots(resolved)
        if s.kind == "keyword"
        and s.default is not NO_DEFAULT
        and s.name not in stated
        and _spellable_default(s.default)
    }


def _class_value_spelling(val: Any, qualified: bool = False) -> Any:
    """A class-VALUED kwarg in the YAML spelling — the in-memory document keeps the class."""
    if not isinstance(val, type):
        return val
    if hasattr(val, "__confluid_configurable__"):
        # Same reasoning as the instance branch: a class-VALUED kwarg needs the
        # unambiguous key, not the shared short name — or, ``qualified``, the
        # importable path so the artifact reloads with no registrations.
        if qualified:
            path = _importable_path(val)
            if path:
                return {TARGET_KEY: path}
        key = get_registry().key_for(val) or getattr(val, "__confluid_name__", None)
        return {TARGET_KEY: key or val.__name__}
    return f"{val.__module__}.{val.__qualname__}"


def dumpable_kwargs(data: Any) -> Dict[str, Any]:
    """The kwargs a live ``@configurable`` object dumps as — the ONE reconstruction rule.

    Shared by the YAML representer (``dump()``) and by :func:`to_markers` (the object graph
    as an in-memory marker document, what ``configure()`` resolves), so the two can never
    disagree about what an object's document is. Per declared slot (``_DUMP_KINDS``): the
    live same-named attribute, else the ctor kwarg captured at construction (an eager class
    that transforms a param); a ``None`` is omitted only when the slot's default is also
    ``None``; a class-valued kwarg names the class; ``__confluid_extra__`` names are added.
    """
    # The ONE enumeration, projected to _DUMP_KINDS. ``slots()`` returns signature
    # order by construction, which is what the dump-key round-trip is pinned on;
    # an unreadable signature yields no signature slots (the old except branch).
    all_slots = slots(data.__class__)
    dump_slots = _dump_slots(data.__class__)
    params = [s.name for s in dump_slots]
    defaults: Dict[str, Any] = {s.name: s.default for s in dump_slots}

    # Ctor kwargs captured at construction (engine stamp on the YAML path,
    # validation-wrap stamp on direct Python construction) — the fallback for
    # an EAGER class that transforms a param instead of storing it verbatim.
    captured = getattr(data, "__confluid_kwargs__", {})

    def _skip_none(param: str, val: Any) -> bool:
        # Suppress dump noise ONLY when the omission is lossless: a ``None``
        # value on a param whose default is also ``None`` reloads identically.
        # A ``None`` on any other default MUST dump as ``param: null`` —
        # Serialization Symmetry (the old unconditional None-skip reloaded the
        # non-None default instead). ``NO_DEFAULT is None`` is False, so a
        # required param's ``None`` still dumps, as before.
        if val is not None:
            return False
        return defaults.get(param, NO_DEFAULT) is None

    kwargs: Dict[str, Any] = {}
    for p in params:
        member = getattr(type(data), p, None)
        if isinstance(member, property):
            # A slot shadowed by a PROPERTY is derived state — reading it would EXECUTE
            # the getter and dump its derived value (a ctor param `device: "auto"` behind a
            # read-only `device` property dumped `_target_: torch.device`, which neither
            # reloads nor re-applies — review 2026-08-19 CD2). The captured ctor kwarg below
            # is the document's value, exactly as for an eager class's transformed param.
            if p in captured and not _skip_none(p, captured[p]):
                kwargs[p] = captured[p]
            continue
        if hasattr(data, p):
            val = getattr(data, p)
            if callable(val):
                # A body slot REBINDING one of the object's own methods
                # (``self.update = self._wrap_update(self.update)`` — the
                # torchmetrics idiom) is machinery, not configuration: no
                # document can carry it, the constructor re-creates it, and a
                # ``**kwargs`` reload fed it back as a REFUSED constructor
                # argument. The stored value may be the bound method itself OR
                # a ``functools.wraps`` closure over it (what torchmetrics
                # stores — a plain function whose ``__wrapped__`` chain ends at
                # the bound method), so unwrap before testing. The narrow
                # ``__self__ is data`` guard keeps a deliberately stored OTHER
                # object's bound method (a callback slot) dumping as before.
                unwrapped = inspect.unwrap(val)
                if inspect.ismethod(unwrapped) and unwrapped.__self__ is data:
                    continue
            if not _skip_none(p, val):
                kwargs[p] = val
        elif p in captured:
            val = captured[p]
            if not _skip_none(p, val):
                kwargs[p] = val

    # A **kwargs class: the captured extras ARE constructor arguments — the declared-slot
    # projection above cannot see them, so `Wrap(a=2, foo=3)` dumped as `{a: 2}` and the
    # reload lost `foo` (review 2026-08-19 CD11). `var_keyword` is not a _DUMP_KINDS member,
    # so the presence test reads the UNfiltered enumeration.
    if any(s.kind == "var_keyword" for s in all_slots):
        for name, val in captured.items():
            if name not in kwargs and name not in params and not _skip_none(name, val):
                kwargs[name] = val

    # Include post-construction attributes set via @configurable
    for name in getattr(data, "__confluid_extra__", []):
        if name in kwargs:
            continue
        val = getattr(data, name, None)
        if val is not None:
            kwargs[name] = val
    return kwargs


def is_dumpable_object(value: Any) -> bool:
    """A live object the dumper represents as a marker: a ``@configurable`` instance, or an
    object confluid built and stamped (``__confluid_class__``)."""
    return hasattr(value.__class__, "__confluid_configurable__") or hasattr(value, "__confluid_class__")


def to_markers(value: Any, memo: Optional[Dict[int, Any]] = None) -> Any:
    """The object graph as an IN-MEMORY marker document — ``dump()`` without the text.

    A live ``@configurable`` object becomes a ``Target`` whose target is its CLASS and whose
    kwargs are :func:`dumpable_kwargs` (recursively converted); a stamped non-configurable
    object becomes a ``Target`` on its stamped class with its captured kwargs; a marker
    already held as an attribute (a deferred body slot) passes through as itself; dicts and
    lists recurse; everything else is a value. ``memo`` (``id(live) -> marker``) makes a
    shared object ONE marker, so identity survives into the resolved tree; the marker's
    ``__confluid_live__`` names the object it stands for, which is how ``configure()`` maps a
    settled marker back to the instance it applies to.
    """
    from confluid.fluid import Fluid, Target

    memo = {} if memo is None else memo
    if isinstance(value, Fluid):
        # A marker held as an attribute (a deferred body slot) is part of the document as
        # itself — a COPY, so the live one is not mutated, with its kwargs converted: they
        # can hold live objects (`Target(Stage, dep=widget)`) that must stay reachable.
        hit = memo.get(id(value))
        if hit is not None:
            return hit
        marker = copy(value)
        memo[id(value)] = marker
        marker.kwargs = {k: to_markers(v, memo) for k, v in value.kwargs.items()}
        marker.__confluid_live__ = value  # type: ignore[attr-defined]
        return marker
    if isinstance(value, dict):
        return {k: to_markers(v, memo) for k, v in value.items()}
    if isinstance(value, list):
        return [to_markers(v, memo) for v in value]
    if not is_dumpable_object(value):
        return value
    hit = memo.get(id(value))
    if hit is not None:
        return hit
    if hasattr(value.__class__, "__confluid_configurable__"):
        target, raw = value.__class__, dumpable_kwargs(value)
    else:
        target, raw = value.__confluid_class__, dict(getattr(value, "__confluid_kwargs__", {}))
    marker = Target(target)
    memo[id(value)] = marker  # BEFORE recursing, so a cycle meets the memo, not the stack
    marker.kwargs = {k: to_markers(v, memo) for k, v in raw.items()}
    marker.__confluid_live__ = value  # type: ignore[attr-defined]
    return marker


def _represent_escaped_str(dumper: Any, data: str) -> Any:
    """Emit `$` as `$$` so interpolation-active text survives a round trip."""
    return dumper.represent_str(data.replace("$", "$$") if "$" in data else data)


def dump(
    obj: Any, *, anchor_names: Optional[Dict[int, str]] = None, qualified: bool = False, defaults: bool = False
) -> str:
    """Serialize a (potentially nested) object tree to YAML.

    ``anchor_names`` maps ``id(value)`` → the anchor NAME to emit when that value
    is reached twice (PyYAML's default is ``id001``, ``id002``, …). The
    preprocessor passes names derived from each shared value's shortest path in
    the document (``preprocess_0``), so an emitted artefact reads without a
    lookup table. A value not in the map keeps PyYAML's default name.

    ``qualified=True`` names each class by its IMPORTABLE dotted path
    (``module.qualname``) instead of the registry key, so the emitted document
    reloads in a COLD process — no registrations, no imports beyond the load
    itself. A class whose path imports to nothing (a ``<locals>`` factory class,
    ``__main__``) keeps the registry key, today's best spelling. The default
    stays the registry key: it is shorter, and it is what a human config writes.

    ``defaults=True`` emits every unbuilt marker — a deferred ``_partial_: true`` slot, or any marker dumped before
    construction — and every object built from a non-``@configurable`` target with each signature parameter it was
    not given that has a default a document can spell, after the ones it was given (a built ``@configurable``
    object already lists every slot). A parameter without a default is left out, and the marker is not changed. Off
    by default: a dump records what was configured; a reader who wants every setting a run uses asks for it.
    """
    obj, dumper = _prepared(obj, anchor_names, qualified, defaults)
    text: str = yaml.dump(obj, Dumper=dumper, **_DUMP_OPTIONS)
    return text


def dump_key(obj: Any, *, qualified: bool = False) -> Tuple[Any, ...]:
    """What ``dump(obj, qualified=qualified)`` would write, as a value to compare — made without writing it.

    The document ``dump()`` is about to write, taken one step before it becomes text. Two EQUAL keys mean
    ``dump()`` writes the same text for both, so a caller that dumps an object again and again only to see
    whether it changed compares keys and writes the text when the key differs::

        key = dump_key(step)
        if key != last_key:
            text, last_key = dump(step), key        # the YAML writer runs only now

    Every rule of the dump decides the key, because the dumper itself builds it: a class's name, a registered
    spelling, a path written as its string, one value held in two places (an anchor in the text). A key can be
    held in a set or a dict; it is no text and is not stable between two versions of confluid — keep the text,
    or a hash of it, where a name must last.
    """
    obj, dumper = _prepared(obj, None, qualified, False)
    return _node_key(dumper(io.StringIO(), **_DUMP_OPTIONS).represent_data(obj), {})


def _node_key(node: Any, seen: Dict[int, Tuple[Any, int]]) -> Tuple[Any, ...]:
    """A represented node as nested tuples. A node reached again is ``("*", n)`` — the text writes an anchor and
    an alias there — so one value in two places and two equal values give two keys, as they give two texts.
    ``seen`` holds each node beside its number, so no id is met again for another node."""
    met = seen.get(id(node))
    if met is not None:
        return ("*", met[1])
    seen[id(node)] = (node, len(seen))
    if isinstance(node, yaml.ScalarNode):
        return (node.tag, node.value, node.style)
    if isinstance(node, yaml.SequenceNode):
        return (node.tag, node.flow_style, tuple(_node_key(member, seen) for member in node.value))
    return (node.tag, node.flow_style, tuple((_node_key(k, seen), _node_key(v, seen)) for k, v in node.value))


def _prepared(obj: Any, anchor_names: Optional[Dict[int, str]], qualified: bool, defaults: bool) -> Tuple[Any, Any]:
    """``obj`` as the dumper is handed it, and the dumper class that writes it — what ``dump()`` and
    ``dump_key()`` share, so the two cannot differ in a rule."""

    class _LocalDumper(CompactDumper):
        _confluid_qualified = qualified
        _confluid_defaults = defaults

        def generate_anchor(self, node: Any) -> Any:  # noqa: ANN401 - PyYAML's own signature
            # PyYAML's Serializer names anchors from a counter. The representer kept
            # ``represented_objects[id(value)] = node`` for every aliasable value, so
            # the node → value direction is one reverse lookup away.
            if anchor_names:
                for object_id, represented in self.represented_objects.items():
                    if represented is node and object_id in anchor_names:
                        return anchor_names[object_id]
            return super().generate_anchor(node)

    # Callable references (module-level functions, builtins) serialize as
    # `!ref:module.qualname` — the loader resolves these via dotted import.
    _LocalDumper.add_representer(types.FunctionType, _represent_callable)
    _LocalDumper.add_representer(types.BuiltinFunctionType, _represent_callable)

    # Register representers for every Fluid subclass upfront — Confluid has a
    # fixed, small set of Fluid shapes, and the traversal below can only register
    # what it has seen. Doing it here closes the gap where a nested marker inside
    # another marker's kwargs would miss out and fall through to
    # `represent_undefined`. PyYAML dispatches on EXACT type, so `PartialClass` needs
    # its own entry even though it is a `Target` subclass.
    from confluid.fluid import PartialClass, Reference, Target

    for _fluid_cls in (Target, PartialClass, Reference):
        _LocalDumper.add_representer(_fluid_cls, _represent_object)

    # A literal `$` in a string is emitted as `$$` — the loader's escape — so a
    # value like `echo $RUN_USER` reloads verbatim instead of interpolating
    # (CD10, review 2026-08-19). Uniform over keys and values (a representer cannot
    # tell them apart); the loader collapses `$$` in keys during pass 6.
    _LocalDumper.add_representer(str, _represent_escaped_str)

    # Catch-all fallback for opaque non-@configurable objects. PyYAML
    # documents add_representer(None, ...) as the catch-all hook, but
    # typeshed types the first arg as `type[Any]` and rejects None.
    _LocalDumper.add_representer(None, _represent_opaque)  # type: ignore[arg-type]

    def _discover_and_register(target: Any, visited: Optional[Set[int]] = None) -> None:
        if visited is None:
            visited = set()
        if id(target) in visited:
            return
        visited.add(id(target))

        from confluid.fluid import Fluid

        if isinstance(target, Fluid):
            # All four Fluid subclasses already have representers registered
            # above; recurse into kwargs to pick up @configurable types nested
            # inside them (so their post-construction attribute round-trip
            # still works).
            for v in getattr(target, "kwargs", {}).values():
                _discover_and_register(v, visited)
            return

        if hasattr(target.__class__, "__confluid_configurable__"):
            _LocalDumper.add_representer(target.__class__, _represent_object)
            # Traverse constructor params — the same _DUMP_KINDS projection the
            # representer walks, so discovery and emission cannot disagree.
            param_set: set[str] = set()
            for s in _dump_slots(target.__class__):
                param_set.add(s.name)
                if isinstance(getattr(target.__class__, s.name, None), property):
                    continue  # derived state — the emission reads the captured kwarg, not the getter (CD2)
                if hasattr(target, s.name):
                    _discover_and_register(getattr(target, s.name), visited)
            # Traverse captured ctor kwargs too — a nested configurable an
            # EAGER class stored under a private attr is reachable ONLY here,
            # and _represent_object will emit it via the captured fallback.
            for v in getattr(target, "__confluid_kwargs__", {}).values():
                _discover_and_register(v, visited)
            # Traverse post-construction attributes (set via @configurable)
            for name in getattr(target, "__confluid_extra__", []):
                if name in param_set:
                    continue
                val = getattr(target, name, None)
                if val is not None:
                    _discover_and_register(val, visited)
        elif hasattr(target, "__confluid_class__"):
            _LocalDumper.add_representer(target.__class__, _represent_object)
            if hasattr(target, "__confluid_kwargs__"):
                for v in target.__confluid_kwargs__.values():
                    _discover_and_register(v, visited)
        elif isinstance(target, (list, tuple)):
            for item in target:
                _discover_and_register(item, visited)
        elif isinstance(target, dict):
            for val in target.values():
                _discover_and_register(val, visited)

    _discover_and_register(obj)
    if isinstance(obj, dict):
        obj = _reemit_dotted_positions(obj)
    return obj, _LocalDumper


def _reemit_dotted_positions(document: Dict[Any, Any]) -> Dict[Any, Any]:
    """Put a dotted delivery's POSITION back into document order — plain YAML's one channel.

    A kwarg a top-level dotted line delivered rides a marker stamp
    (:func:`confluid.fluid.dotted_positions_of`) that plain YAML cannot carry, so a
    dump of the bare mapping would replay its contest differently — the settled
    value would sit at the MARKER's position and a bare key the dotted line beat
    would win the reload (breaking ``load(emit(x)) == load(x)``). Re-emitting the
    line — ``t.lr: <settled value>``, inserted right after the last sibling key it
    out-positioned — restores the order, exactly the way a class block survives in
    an emitted document and replays. The marker body keeps the settled value too
    (the replayed fold overwrites it with itself); reloading re-stamps, so
    ``emit(emit(x)) == emit(x)`` holds.
    """
    from confluid.fluid import Fluid, dotted_positions_of

    inserts: List[Tuple[int, str, Any]] = []  # (insert-after root index, dotted key, settled value)
    root_index = {k: i for i, k in enumerate(document)}

    def walk(node: Any, path: Tuple[str, ...], seen: Dict[int, Any]) -> None:
        if id(node) in seen:
            return
        seen[id(node)] = node  # id-keyed store: the value IS the pin (architecture record 16)
        if isinstance(node, Fluid):
            for kwarg, beats in dotted_positions_of(node).items():
                if kwarg not in node.kwargs:
                    continue
                after = max((root_index[b] for b in beats if b in root_index), default=-1)
                inserts.append((after, ".".join((*path, kwarg)), node.kwargs[kwarg]))
            for k, v in node.kwargs.items():
                if isinstance(k, str):
                    walk(v, (*path, k), seen)
            return
        if isinstance(node, dict):
            for k, v in node.items():
                if isinstance(k, str):
                    walk(v, (*path, k), seen)

    for key, value in document.items():
        if isinstance(key, str):
            walk(value, (key,), {})
    if not inserts:
        return document

    out: Dict[Any, Any] = {}
    for index, (key, value) in enumerate(document.items()):
        out[key] = value
        for after, dotted_key, dotted_value in inserts:
            if after == index:
                out[dotted_key] = dotted_value
    for after, dotted_key, dotted_value in inserts:
        if after == -1 or after >= len(document):
            out.setdefault(dotted_key, dotted_value)
    return out
