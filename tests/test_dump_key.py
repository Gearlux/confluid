"""``dump_key`` — has what ``dump()`` would write changed? Answered without writing it.

A caller that dumps an object again and again only to compare the text with the last one (a cache named by a hash
of the dump) pays the YAML writer every time. ``dump_key(obj)`` is the document ``dump()`` is about to write, taken
one step before it becomes text, as a value to compare: two equal keys mean the same text.
"""

from pathlib import PurePosixPath
from typing import Any, List, Tuple

import pytest
import yaml

from confluid import PartialClass, Target, configurable, dump, dump_key
from confluid.dumper import register_dump_spelling


@configurable
class KeyStep:
    def __init__(self, value: Any = 1, inner: Any = None) -> None:
        self.value = value
        self.inner = inner


class _Vector:
    """A third-party value: not configurable, written by a registered spelling."""

    def __init__(self, values: List[float]) -> None:
        self.values = list(values)


def _corpus() -> List[Tuple[str, Any]]:
    shared = [1, 2]
    return [
        ("a step", KeyStep(value=1)),
        ("the same step built again", KeyStep(value=1)),
        ("another value", KeyStep(value=2)),
        ("True where 1 was", KeyStep(value=True)),
        ("1.0 where 1 was", KeyStep(value=1.0)),
        ("the text '1'", KeyStep(value="1")),
        ("no value", KeyStep(value=None)),
        ("a list", KeyStep(value=[1, 2])),
        ("a longer list", KeyStep(value=[1, 2, 3])),
        ("one list in two slots", KeyStep(value=shared, inner=shared)),
        ("two equal lists", KeyStep(value=[1, 2], inner=[1, 2])),
        ("a nested step", KeyStep(inner=KeyStep(value=5))),
        ("a nested step with another value", KeyStep(inner=KeyStep(value=6))),
        ("a path", KeyStep(value=PurePosixPath("/data/a"))),
        ("another path", KeyStep(value=PurePosixPath("/data/b"))),
        ("the path's text", KeyStep(value="/data/a")),
        ("a marker of the step", Target(KeyStep, value=1)),
        ("a deferred marker", PartialClass(KeyStep, value=1)),
        ("two steps in a list", [KeyStep(value=1), KeyStep(value=2)]),
        ("a step in a dict", {"a": KeyStep(value=1)}),
    ]


def test_two_keys_are_equal_exactly_where_the_two_texts_are() -> None:
    made = [(label, dump_key(obj), dump(obj)) for label, obj in _corpus()]
    same_text = 0
    for i, (first, first_key, first_text) in enumerate(made):
        for second, second_key, second_text in made[i + 1 :]:
            assert (first_key == second_key) == (first_text == second_text), (
                f"{first!r} and {second!r}: the keys are {'equal' if first_key == second_key else 'different'}, "
                f"the texts are {'equal' if first_text == second_text else 'different'}"
            )
            same_text += first_text == second_text
    # the corpus holds pairs of both kinds, or the check above proves nothing: a step and the same step built
    # again, a step and its marker, a path and its text
    assert same_text == 4, same_text


def test_a_change_made_on_a_built_object_changes_its_key() -> None:
    step = KeyStep(value=[1, 2], inner=KeyStep(value=5))
    seen = [dump_key(step)]
    step.value.append(3)  # a list changed in place
    seen.append(dump_key(step))
    step.inner.value = 6  # a setting of a nested object
    seen.append(dump_key(step))
    assert len(set(seen)) == 3, "three states, three keys (and a key can be held in a set)"
    step.value, step.inner.value = [1, 2], 5
    assert dump_key(step) == seen[0], "the settings put back give the first key again"


def test_a_registered_spelling_decides_the_key_as_it_decides_the_text() -> None:
    register_dump_spelling(_Vector, lambda vector: {"values": list(vector.values)})
    held = _Vector([1.0])
    step = KeyStep(value=held)
    key, text = dump_key(step), dump(step)
    held.values.append(2.0)  # nothing the step itself holds changed; what the spelling writes did
    assert dump(step) != text and dump_key(step) != key


def test_the_key_follows_qualified_as_the_text_does() -> None:
    step = KeyStep(value=1)
    assert dump(step, qualified=True) != dump(step), "the class by its importable path, not its registry key"
    assert dump_key(step, qualified=True) != dump_key(step)
    assert dump_key(step, qualified=True) == dump_key(KeyStep(value=1), qualified=True)


def test_a_key_is_made_without_writing_text(monkeypatch: pytest.MonkeyPatch) -> None:
    def refuse(*args: Any, **kwargs: Any) -> None:
        raise AssertionError("dump_key wrote YAML text")

    monkeypatch.setattr(yaml.emitter.Emitter, "emit", refuse)
    assert dump_key(KeyStep(value=1)) == dump_key(KeyStep(value=1))
    with pytest.raises(AssertionError, match="wrote YAML text"):
        dump(KeyStep(value=1))  # the writer this test refuses is the one dump() uses
