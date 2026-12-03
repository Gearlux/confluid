"""Tests for ``confluid.introspect`` — the ONE shared ``__init__``-body AST scan.

The three projections replace what used to be three near-identical scanners
(loader names / pydantic annotations / pydantic lazy). The per-kind visibility
rules are the semantic contract: ``AugAssign`` and literal ``setattr`` slots
are broadcast-visible NAMES but never pydantic fields or lazy slots.
"""

import importlib.util
import inspect
import sys
import tokenize
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType
from typing import Any, Tuple, Type

import pytest

from confluid import PartialClass, SourceChangedError, collect_report, configurable, dump, load, register, to_pydantic
from confluid.broadcast import _get_param_kinds
from confluid.introspect import (
    init_partial_setattr_names,
    init_setattr_names,
    init_source_available,
    scan_init_body,
    slots,
)
from confluid.partial import Partial, partial_param_names


class _AllKinds:
    def __init__(self) -> None:
        self.plain = 1
        self.annotated: int = 2
        self.plain_first = 3
        self.plain_first: int = 4  # type: ignore[no-redef]  # AnnAssign AFTER a plain Assign — first wins
        self.counter = 0
        self.counter += 1
        setattr(self, "via_setattr", 5)
        setattr(self, "_private_setattr", 6)
        self._private = 7
        if True:
            self.nested = 8  # inside a branch — ast.walk must see it


class _LazySlots:
    def __init__(self) -> None:
        self.optimizer: Any = PartialClass(dict)
        self.plain_slot: Any = dict()
        self.qualified: Any = _Ns.PartialClass(dict)


class _Ns:
    PartialClass: Any = staticmethod(PartialClass)


def test_scan_records_all_four_kinds_in_walk_order() -> None:
    slots = scan_init_body(_AllKinds.__init__)
    kinds = {(s.name, s.kind) for s in slots}
    assert ("plain", "assign") in kinds
    assert ("annotated", "annassign") in kinds
    assert ("counter", "augassign") in kinds
    assert ("via_setattr", "setattr") in kinds
    assert ("nested", "assign") in kinds  # nested-in-if pinned
    names = {s.name for s in slots}
    assert "_private" not in names and "_private_setattr" not in names


def test_names_projection_is_the_widest() -> None:
    names = init_setattr_names(_AllKinds.__init__)
    assert {"plain", "annotated", "plain_first", "counter", "via_setattr", "nested"} <= names


def test_lazy_projection_matches_bare_and_qualified_calls_only() -> None:
    lazy = init_partial_setattr_names(_LazySlots.__init__)
    assert lazy == {"optimizer", "qualified"}


def test_scan_returns_empty_without_source() -> None:
    assert scan_init_body(dict.__init__) == ()
    assert init_setattr_names(dict) == set()


# review 2026-08-13 I1 — `self.start, self.stop = 0, 10` declares the same two slots as
# two plain assignments; the scan read only a bare `self.x` target, so both were
# invisible: a bare key silently did not land and the schema listed no fields.


@configurable
class _TwoLines:
    def __init__(self) -> None:
        self.start = 0
        self.stop = 10


@configurable
class _OneLine:
    def __init__(self) -> None:
        self.start, self.stop = 0, 10


@configurable
class _Starred:
    def __init__(self) -> None:
        self.head, *self.tail = [1, 2, 3]


def test_a_tuple_assignment_declares_each_self_attribute() -> None:
    by_name = {s.name: s for s in slots(_OneLine)}
    assert {n: (s.kind, s.default) for n, s in by_name.items()} == {
        "start": ("body_slot", 0),  # the literal PAIRED with its target, not the whole tuple
        "stop": ("body_slot", 10),
    }
    assert {s.name for s in slots(_Starred)} == {"head", "tail"}


def test_a_tuple_assigned_class_behaves_like_the_two_line_one() -> None:
    for cls in ("_TwoLines", "_OneLine"):
        with collect_report() as report:
            w = load(f"w: !class:{cls}\nstop: 50\n")["w"]
            addressed = load(f"w: !class:{cls} {{stop: 60}}\n")["w"]
        assert (w.stop, addressed.stop) == (50, 60), cls
        assert report.failed == [], cls  # no "has no attribute 'stop'"
    assert list(to_pydantic(_OneLine).model_fields) == list(to_pydantic(_TwoLines).model_fields) == ["start", "stop"]


class _NotSettings:
    def __init__(self, path: str = "x") -> None:
        self._a, self._b = 0, 1  # private: never a slot
        for self.i in range(3):  # a loop counter is not a setting
            pass
        with open(path) as self.stream:  # nor is an open resource
            pass


def test_private_loop_and_with_targets_stay_invisible() -> None:
    assert {s.name for s in scan_init_body(_NotSettings.__init__)} == set()


# review 2026-08-13 I3 — a class with no ``__init__`` anywhere resolves to
# ``object.__init__`` = ``(*args, **kwargs)``, which read as "accepts every key":
# every bare key in the document landed on it, and an addressed key reached
# ``object.__init__`` and crashed. It declares nothing, like an empty ``__init__``.


@configurable
class _NoInit:
    def __call__(self, x: float) -> float:
        return x / 255


@configurable
class _EmptyInit:
    def __init__(self) -> None:
        pass

    def __call__(self, x: float) -> float:
        return x / 255


@configurable
class _ClassAttrNoInit:
    factor = 255.0


class _BaseWithInit:
    def __init__(self, size: int = 8) -> None:
        self.size = size


@configurable
class _InheritsInit(_BaseWithInit):
    pass


def test_a_class_without_any_init_declares_nothing_like_an_empty_init() -> None:
    assert slots(_NoInit) == slots(_EmptyInit) == ()
    for cls in ("_NoInit", "_EmptyInit"):
        op = load(f"op: !class:{cls}\nbatch_size: 32\nname: resnet50\n")["op"]
        assert not hasattr(op, "batch_size") and not hasattr(op, "name"), cls
        assert "batch_size" not in dump(op), cls
        with collect_report() as report:
            addressed = load(f"op: !class:{cls} {{batch_size: 32}}\n")["op"]  # was a crash for _NoInit
        assert addressed.batch_size == 32, cls
        assert [(f.key, f.reason) for f in report.failed] == [("batch_size", "unknown-attribute")], cls


def test_a_class_attribute_and_an_inherited_init_still_declare_their_slots() -> None:
    s = load("op: !class:_ClassAttrNoInit\nfactor: 1.0\nbatch_size: 32\n")["op"]
    assert (s.factor, hasattr(s, "batch_size")) == (1.0, False)
    c = load("op: !class:_InheritsInit\nsize: 64\nbatch_size: 32\n")["op"]
    assert (c.size, hasattr(c, "batch_size")) == (64, False)


def test_scan_sees_through_configurable_wrapper() -> None:
    """THE load-bearing pin: ``@configurable`` replaces ``__init__`` with a
    ``functools.wraps`` validation wrapper; ``inspect.getsource`` follows
    ``__wrapped__`` so the scan parses the ORIGINAL constructor body — never
    the wrapper's. If this breaks, every post-init body slot silently
    disappears from broadcasting AND ``to_pydantic``."""

    @configurable
    class Trainer:
        def __init__(self, lr: float = 0.01) -> None:
            self.lr = lr
            self.optimizer: Any = PartialClass(dict)
            self.loss_fn = "cross-entropy"

    wrapped_init = Trainer.__dict__["__init__"]
    assert getattr(wrapped_init, "__confluid_validated__", False)  # it IS the wrapper
    names = init_setattr_names(wrapped_init)
    assert {"lr", "optimizer", "loss_fn"} <= names
    assert "optimizer" in init_partial_setattr_names(wrapped_init)


# ---------------------------------------------------------------------------
# A string annotation resolves, or degrades to Any — it never LEAKS
# (review 2026-08-13 I4, I5)
#
# Two spellings put a string where a type belongs: a QUOTED annotation (the
# common "avoid a top-level import" habit) and PEP 563, which stringifies every
# annotation in a module. Both leaked the raw ``str`` as ``Slot.annotation``, so
# every reader that asks a question OF the annotation — is this slot deferred?
# does it take a list? — silently answered no.
#
# These classes are MODULE-level on purpose: ``get_type_hints`` resolves against
# the defining module's globals, so a class nested in a test function cannot see
# names the test imported locally.
# ---------------------------------------------------------------------------


class _Optim:
    """A stand-in flow target for the quoted-annotation pins."""


@configurable(validate=False)
class _QuotedBody:
    def __init__(self) -> None:
        self.optimizer: "Partial[_Optim]" = None  # type: ignore[assignment]


@configurable(validate=False)
class _BareBody:
    def __init__(self) -> None:
        self.optimizer: Partial[_Optim] = None  # type: ignore[assignment]


@configurable(validate=False)
class _QuotedParam:
    def __init__(self, optimizer: "Partial[_Optim]" = None) -> None:  # type: ignore[assignment]
        self.optimizer = optimizer


@configurable(validate=False)
class _MysteryBody:
    def __init__(self) -> None:
        self.thing: "NoSuchTypeAnywhere" = None  # type: ignore[assignment,name-defined] # noqa: F821


def test_a_quoted_body_slot_annotation_resolves_like_the_bare_one() -> None:
    """I4: the quoting is the ONLY difference between these two classes."""
    assert partial_param_names(_QuotedBody) == partial_param_names(_BareBody) == {"optimizer"}

    quoted = {s.name: s.annotation for s in slots(_QuotedBody)}["optimizer"]
    bare = {s.name: s.annotation for s in slots(_BareBody)}["optimizer"]
    assert not isinstance(quoted, str), "a raw string must never reach Slot.annotation"
    assert quoted == bare


def test_a_quoted_CONSTRUCTOR_PARAM_annotation_is_unchanged() -> None:
    """The half that always worked — ``get_type_hints`` resolves it. Pinned so the
    two declaration halves cannot drift apart again."""
    assert partial_param_names(_QuotedParam) == {"optimizer"}


def test_an_UNRESOLVABLE_quoted_annotation_degrades_to_Any() -> None:
    """Best-effort by contract: the slot is always surfaced and only its precision
    is lost — never as a leaked string."""
    assert {s.name: s.annotation for s in slots(_MysteryBody)}["thing"] is Any


def test_one_unresolvable_hint_does_not_punish_the_whole_signature() -> None:
    """I5: ``get_type_hints`` is all-or-nothing, so ONE bad name emptied the map and
    every parameter fell back to its raw PEP-563 string.

    ``PipeClean`` is the same class minus the bad parameter, so the two must agree
    on every parameter they share.
    """
    from pep563_helpers import Pipe, PipeClean

    assert partial_param_names(Pipe) == {"optimizer"}, "the deferral must survive"
    assert _get_param_kinds(Pipe)["stages"] == "list", "the list routing must survive"

    pipe = {s.name: s.annotation for s in slots(Pipe)}
    clean = {s.name: s.annotation for s in slots(PipeClean)}
    assert pipe["stages"] == clean["stages"]
    assert pipe["optimizer"] == clean["optimizer"]
    assert pipe["precision"] is Any, "only the unresolvable one degrades"

    for name, annotation in pipe.items():
        assert not isinstance(annotation, str), f"{name} leaked a raw string"


def test_pep563_body_slots_resolve_too() -> None:
    """The same module-level stringification reaches body slots by a different path."""
    from pep563_helpers import PipeBodySlots

    assert partial_param_names(PipeBodySlots) == {"optimizer"}
    annotations = {s.name: s.annotation for s in slots(PipeBodySlots)}
    assert annotations["precision"] is Any
    for name, annotation in annotations.items():
        assert not isinstance(annotation, str), f"{name} leaked a raw string"


# --------------------------------------------------------------------------- the N-tail slot rows (review 2026-08-19)


def test_a_quoted_forward_ref_INSIDE_a_subscript_keeps_the_deferral() -> None:
    """N5 — `Partial["OptimN5"]` on a body slot evals to a ForwardRef inside the
    subscript (never a plain string, so the I4 re-resolve does not fire); it is
    evaluated in the module scope now, exactly as get_type_hints does for the
    identical ctor-param spelling."""
    from confluid import load

    @configurable(validate=False)
    class TrainerBody:
        def __init__(self) -> None:
            self.optimizer: Partial["OptimN5"] = None  # type: ignore[assignment]  # the lazy-slot idiom

    assert partial_param_names(TrainerBody) == {"optimizer"}
    loaded = load("t: {_target_: TrainerBody, optimizer: {_target_: OptimN5, lr: 0.5}}")["t"]
    assert isinstance(loaded.optimizer, PartialClass)  # NOT built — OptimN5 needs its runtime arg


@configurable(validate=False)
class OptimN5:
    def __init__(self, params: Any, lr: float = 0.1) -> None:
        self.lr = lr


def _module_level_collate(batch: Any) -> Any:
    return batch


def test_a_none_valued_or_assigned_callable_class_attribute_is_a_slot() -> None:
    """N6 — `timeout = None` and `collate_fn = <function>` are public settable
    class attributes (the documented accept-list); a METHOD stays invisible."""

    @configurable
    class Loader:
        timeout = None
        collate_fn = _module_level_collate
        batch_size = 32

        def method(self) -> int:
            return 1

        def __init__(self, path: str = "") -> None:
            self.path = path

    names = {s.name: s.kind for s in slots(Loader)}
    assert names["timeout"] == "class_attr"
    assert names["collate_fn"] == "class_attr"
    assert names["batch_size"] == "class_attr"
    assert "method" not in names


def test_a_cached_property_is_derived_state_not_a_slot() -> None:
    """N7 — the memoized variant answers like the plain property: invisible, and
    a bare sweep key does not overwrite it."""
    from functools import cached_property

    from confluid import load

    @configurable
    class Source:
        def __init__(self, path: str = "data") -> None:
            self.path = path

        @property
        def size(self) -> int:
            return len(self.path)

        @cached_property
        def count(self) -> int:
            return len(self.path)

    names = {s.name for s in slots(Source)}
    assert "count" not in names and "size" not in names
    swept = load("src: {_target_: Source}\ncount: 999\nsize: 999")["src"]
    assert swept.count == 4 and swept.size == 4


def test_a_slots_class_body_slot_is_a_body_slot_not_a_class_attr() -> None:
    """N8 — the member descriptor steps aside so the body scan claims the name."""

    @configurable
    class SlottedPoint:
        __slots__ = ("x", "label")

        def __init__(self, x: float = 0.0) -> None:
            self.x = x
            self.label = "p"

    names = {s.name: s.kind for s in slots(SlottedPoint)}
    assert names["label"] == "body_slot"


def test_a_literal_body_slot_default_reaches_Slot_default() -> None:
    """N17 — `self.batch_size: int = 32` carries 32, not NO_DEFAULT; a
    non-literal value stays unknown."""
    from confluid.introspect import NO_DEFAULT

    @configurable
    class Loader:
        def __init__(self, path: str = "data") -> None:
            self.path = path
            self.batch_size: int = 32
            self.derived = path.upper()

    by_name = {s.name: s.default for s in slots(Loader)}
    assert by_name["batch_size"] == 32
    assert by_name["derived"] is NO_DEFAULT


# ---------------------------------------------------------------------------
# a source file rewritten after its import
# ---------------------------------------------------------------------------

#: The module as it is imported: ``Settings.__init__`` starts on line 4.
_AS_IMPORTED = """LIMIT = 1

class Settings:
    def __init__(self) -> None:
        self.size = 1
"""

#: What the file holds afterwards, each leaving something else than that constructor on line 4.
_REWRITES = {
    "line-4-ends-a-string": '"""A docstring\nadded since,\nover several\nlines."""\n' + _AS_IMPORTED,
    "line-4-is-other-code": "A = 1\nB = 2\nC = 3\nD = 4\n" + _AS_IMPORTED,
    "line-4-is-another-function": "A = 1\nB = 2\n\ndef helper(self):\n    self.other = 2\n" + _AS_IMPORTED,
    "line-4-is-another-class-s-constructor": (
        "LIMIT = 1\n\nclass Other:\n    def __init__(self) -> None:\n        self.other = 2\n\n" + _AS_IMPORTED
    ),
    "the-file-does-not-parse": "class Settings:\n    def __init__(self) -> None:\n        pass\n    (\n",
    "the-file-ends-before-line-4": "LIMIT = 1\n",
    "the-file-is-empty": "",
}


def _imported(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source: str) -> Tuple[ModuleType, Path]:
    """``source`` written to a file of its own and imported from it."""
    path = tmp_path / "rewritten.py"
    path.write_text(source)
    spec = importlib.util.spec_from_file_location(f"confluid_rewritten_{tmp_path.name}", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    monkeypatch.setitem(sys.modules, spec.name, module)
    spec.loader.exec_module(module)
    return module, path


@pytest.mark.parametrize("scan", [scan_init_body, init_source_available])
@pytest.mark.parametrize("rewrite", list(_REWRITES))
def test_a_source_rewritten_since_its_import_is_refused_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, rewrite: str, scan: Any
) -> None:
    module, path = _imported(tmp_path, monkeypatch, _AS_IMPORTED)
    path.write_text(_REWRITES[rewrite])
    with pytest.raises(SourceChangedError) as caught:
        scan(module.Settings.__init__)
    assert str(caught.value) == (
        f"{path}:4: Settings.__init__ is no longer there: the file changed after it was imported. "
        "Restart the process to load the file as it is now."
    )


def test_load_names_the_rewritten_file(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    module, path = _imported(tmp_path, monkeypatch, _AS_IMPORTED)
    register(module.Settings)
    path.write_text(_REWRITES["line-4-ends-a-string"])
    with pytest.raises(SourceChangedError, match="rewritten.py:4: Settings.__init__"):
        load("thing: !class:Settings\n")


@pytest.mark.parametrize("scan", [scan_init_body, init_source_available])
def test_a_source_changed_below_the_constructor_is_still_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, scan: Any
) -> None:
    module, path = _imported(tmp_path, monkeypatch, _AS_IMPORTED)
    path.write_text(_AS_IMPORTED + "\nADDED = 2\n")
    assert scan(module.Settings.__init__)


def test_a_source_file_that_is_gone_is_no_source(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    module, path = _imported(tmp_path, monkeypatch, _AS_IMPORTED)
    path.unlink()
    assert scan_init_body(module.Settings.__init__) == ()
    assert not init_source_available(module.Settings.__init__)


def test_a_file_that_cannot_be_decoded_is_no_source(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    module, path = _imported(tmp_path, monkeypatch, _AS_IMPORTED)
    path.write_bytes(b"\xff\xfe\x00 not text")
    assert init_source_available(module.Settings.__init__) is False
    assert scan_init_body(module.Settings.__init__) == ()


@pytest.mark.parametrize("error", [OSError, SyntaxError, tokenize.TokenError])
def test_a_read_refused_over_an_unchanged_file_is_no_source(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, error: Type[Exception]
) -> None:
    module, _ = _imported(tmp_path, monkeypatch, _AS_IMPORTED)

    def refuse(_: object) -> str:
        raise error("could not get source code")

    monkeypatch.setattr(inspect, "getsource", refuse)
    assert scan_init_body(module.Settings.__init__) == ()
    assert not init_source_available(module.Settings.__init__)


def test_an_unchanged_file_is_never_called_changed(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Constructors whose source does not start with a plain ``def`` line, or does not parse on its own."""
    module, _ = _imported(
        tmp_path,
        monkeypatch,
        '''def keep(*_):
    return lambda function: function

class Decorated:
    @keep(
        1,
    )
    def __init__(self) -> None:
        self.size = 1

class Assigned:
    __init__ = lambda self: None

class Flush:
    def __init__(self) -> None:
        self.text = """a line
at the margin"""

class Branched:
    if True:
        def __init__(self) -> None:
            self.size = 1

class Generic[T]:
    def __init__(self) -> None:
        self.size = 1

def make():
    class Inner:
        def __init__(self) -> None:
            self.size = 1
    global Declared
    class Declared:
        def __init__(self) -> None:
            self.size = 1
    return Inner

Made = make()

class Patched:
    pass

def __init__(self) -> None:
    self.size = 1

# A function patched onto a class, its code object renamed to match.
__init__.__code__ = __init__.__code__.replace(co_qualname="Patched.__init__")
Patched.__init__ = __init__
''',
    )
    for cls in (module.Branched, module.Generic, module.Made, module.Declared, module.Patched):
        assert [slot.name for slot in scan_init_body(cls.__init__)] == ["size"], cls.__qualname__
    assert [slot.name for slot in scan_init_body(module.Decorated.__init__)] == ["size"]
    assert scan_init_body(module.Assigned.__init__) == ()
    # A string reaching the margin keeps the method from parsing on its own: no body slots, and no complaint.
    assert scan_init_body(module.Flush.__init__) == ()
    assert init_source_available(module.Flush.__init__)


def test_a_constructor_without_a_source_file_is_no_source() -> None:
    @dataclass
    class Generated:
        size: int = 1

    for constructor in (Generated.__init__, object.__init__):
        assert scan_init_body(constructor) == ()
        assert not init_source_available(constructor)
