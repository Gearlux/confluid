"""``${here}`` — the folder of the file it is written in (docs/architecture.md §46)."""

from pathlib import Path
from typing import Any

import pytest

from confluid import ConfigurationError, configurable, dump, load


@configurable
class HereHolder:
    def __init__(self, folder: str = "", other: Any = None) -> None:
        self.folder = folder
        self.other = other


def _written(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


@pytest.fixture
def root(tmp_path: Path) -> Path:
    return tmp_path.resolve()


def test_it_is_the_folder_of_the_file_and_a_path_from_it(root: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    file = _written(root / "graphs" / "flow.yaml", 'a: ${here}\nb: ${here:../data/x}\nc: ["${here:.}/y"]\n')
    monkeypatch.chdir(root)  # the working directory has no say
    held = load(file)
    assert held == {"a": str(root / "graphs"), "b": str(root / "data" / "x"), "c": [f"{root}/graphs/y"]}


def test_an_included_file_names_its_own_folder(root: Path) -> None:
    _written(root / "shared" / "part.yaml", "part: ${here:x}\n")
    file = _written(root / "graphs" / "flow.yaml", "include: ../shared/part.yaml\nown: ${here:x}\n")
    assert load(file) == {"part": str(root / "shared" / "x"), "own": str(root / "graphs" / "x")}


def test_an_include_a_scope_exposes_names_its_own_folder(root: Path) -> None:
    _written(root / "shared" / "part.yaml", "part: ${here:x}\n")
    text = "on: !scope:debug\n  include: ../shared/part.yaml\n  own: ${here:x}\n"
    file = _written(root / "graphs" / "flow.yaml", text)
    assert load(file, scopes=["debug"]) == {"part": str(root / "shared" / "x"), "own": str(root / "graphs" / "x")}


@pytest.mark.parametrize(
    "block",
    [
        "!class:HereHolder\n  folder: ${here:x}",
        "\n  _target_: HereHolder\n  folder: ${here:x}",
    ],
)
def test_every_spelling_of_a_marker_reads_it(root: Path, block: str) -> None:
    file = _written(root / "flow.yaml", f"node: {block}\n")
    assert load(file)["node"].folder == str(root / "x")


def test_a_fallback_may_name_it(root: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    file = _written(root / "flow.yaml", "out: ${env:HERE_TEST_OUT,${here:runs}}/a\n")
    monkeypatch.delenv("HERE_TEST_OUT", raising=False)
    assert load(file) == {"out": f"{root}/runs/a"}
    monkeypatch.setenv("HERE_TEST_OUT", "/elsewhere")
    assert load(file) == {"out": "/elsewhere/a"}


def test_the_raw_document_carries_the_path_and_loads_to_the_same(root: Path) -> None:
    file = _written(root / "flow.yaml", "a: ${here:x}\nb: ${env:HOME}\n")
    raw = load(file, until="raw")
    assert raw == {"a": str(root / "x"), "b": "${env:HOME}"}
    assert load(raw) == load(file)


def test_a_held_text_has_the_folder_of_its_file(root: Path) -> None:
    file = root / "graphs" / "flow.yaml"
    assert load(file, texts={file: "a: ${here:../x}\n"}) == {"a": str(root / "x")}


def test_a_dollar_in_the_folder_is_text(root: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("SHOP", "wrong")
    file = _written(root / "my$SHOP" / "flow.yaml", "node: !class:HereHolder\n  folder: ${here:x}\n")
    assert load(file)["node"].folder == str(root / "my$SHOP" / "x")


def test_an_escaped_one_is_text(root: Path) -> None:
    file = _written(root / "flow.yaml", "node: !class:HereHolder\n  folder: $${here:x}\n")
    assert load(file)["node"].folder == "${here:x}"


@pytest.mark.parametrize("data", ["a: ${here:x}\n", "a: ${here}/x\n", {"a": "${here:x}"}])
def test_a_value_read_from_no_file_is_refused(data: Any) -> None:
    with pytest.raises(ConfigurationError, match="read from no file"):
        load(data)


@pytest.mark.parametrize("path", ["/abs", "${env:HOME}/x"])
def test_only_a_relative_path_written_out_is_taken(root: Path, path: str) -> None:
    file = _written(root / "flow.yaml", f"a: ${{here:{path}}}\n")
    with pytest.raises(ConfigurationError, match="takes a path from the file's own folder") as refused:
        load(file)
    assert str(file) in str(refused.value)


def test_a_dump_writes_the_path(root: Path) -> None:
    file = _written(root / "flow.yaml", "node: !class:HereHolder\n  folder: ${here:x}\n")
    assert str(root / "x") in dump(load(file)["node"])
