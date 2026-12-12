"""
Confluid: Modern, hierarchical configuration and dependency injection.

The pydantic-powered schema-export API (``to_pydantic``, ``confluid_class_of``)
is exposed lazily via :pep:`562` ``__getattr__`` so importing confluid never
requires pydantic — it is the optional ``confluid[pydantic]`` extra. Accessing
those names without pydantic installed raises an ``ImportError`` naming the
extra.

``__all__`` is the CURATED public surface: internal
machinery (validation plumbing, scope resolution, annotation predicates,
marker internals) stays importable from its home module but is deliberately
not re-exported here.
"""

from importlib.metadata import PackageNotFoundError, version
from typing import TYPE_CHECKING, Any

# Each name from its REAL home — laundering these through the `engine` compat
# shim gave the shim internal consumers, defeating any future zero-user audit.
from confluid.broadcast import accepts_any_key, accepts_broadcast, accepts_key, declares_key
from confluid.configurator import configure, configure_from_file
from confluid.decorators import configurable, output, register
from confluid.dumper import dump, dump_key, register_dump_spelling
from confluid.engine import cast, flow, get_configurable_attrs
from confluid.exceptions import (
    AmbiguousClassError,
    CircularIncludeError,
    ConfigFileNotFoundError,
    ConfigurableDefinitionError,
    ConfigurationError,
    ConfluidError,
    ConstructionError,
    IntrospectionError,
    PythonDumpError,
    ReferenceResolutionError,
    ScopeError,
    SourceChangedError,
    UnknownClassError,
    ValidationModeError,
    WorkspaceEnvError,
)
from confluid.fluid import Fluid, PartialClass, Reference, Target, format_yaml_loc
from confluid.llm_schema import sanitize_schema
from confluid.loader import get_app_name, load, resolve_config_path, set_app_name
from confluid.mandatory import Mandatory, mandatory_param_names
from confluid.merger import deep_merge, expand_dotted_keys
from confluid.no_broadcast import NoBroadcast, no_broadcast_param_names
from confluid.notes import (
    DocumentNotes,
    KeyNote,
    ScopeNote,
    SourceParam,
    document_notes,
    source_param_docs,
    source_params,
)

# ``Partial`` is re-exported as an IMPORT, never ``Partial = partial.Partial``: a
# plain assignment loses the alias's genericity for a type checker, so every
# downstream ``Partial[DataLoader]`` became `Bad number of arguments for type
# alias, expected 0, given 1` (measured in three real slots). An import alias
# stays the same generic alias.
from confluid.partial import Partial, partial_param_names
from confluid.python_dump import dump_python
from confluid.registry import Marks, get_registry, load_configurables, marks, qualname
from confluid.report import ConfigurationReport
from confluid.resolver import parse_value
from confluid.schema import (
    InputSpec,
    OutputSpec,
    get_hierarchy,
    get_hierarchy_from_instance,
    input_specs,
    output_specs,
    parse_param_docs,
    shortest_unique_paths,
    type_label,
)
from confluid.scopes import default_scopes, discover_boolean_scopes, discover_dimension_values, discover_dimensions
from confluid.state import active_context, collect_report
from confluid.validation import ValidationMode, ValidationPolicy, get_policy, reset_policy, set_policy, validate_model

try:
    # Single source of truth: the installed distribution's metadata, i.e. pyproject.toml's
    # `version` (the distribution is `confluid`). Never type the number in here as well.
    __version__ = version("confluid")
except PackageNotFoundError:  # pragma: no cover - uninstalled source checkout
    __version__ = "0.0.0.dev0"

# --------------------------------------------------------------------------- #
__all__ = [
    "ConfluidError",
    "ConfigurationError",
    "AmbiguousClassError",
    "CircularIncludeError",
    "ReferenceResolutionError",
    "UnknownClassError",
    "ConfigurableDefinitionError",
    "ValidationModeError",
    "ScopeError",
    "ConfigFileNotFoundError",
    "ConstructionError",
    "WorkspaceEnvError",
    "IntrospectionError",
    "PythonDumpError",
    "SourceChangedError",
    "configurable",
    "register",
    "output",
    "get_registry",
    "load_configurables",
    "Marks",
    "marks",
    "load",
    "resolve_config_path",
    "set_app_name",
    "get_app_name",
    "active_context",
    "deep_merge",
    "expand_dotted_keys",
    "parse_value",
    "qualname",
    "dump",
    "dump_key",
    "dump_python",
    "register_dump_spelling",
    "configure",
    "configure_from_file",
    "ConfigurationReport",
    "collect_report",
    "Fluid",
    "Target",
    "Reference",
    "flow",
    "cast",
    "format_yaml_loc",
    "Partial",
    "PartialClass",
    "partial_param_names",
    "Mandatory",
    "mandatory_param_names",
    "NoBroadcast",
    "no_broadcast_param_names",
    "get_hierarchy",
    "get_hierarchy_from_instance",
    "input_specs",
    "output_specs",
    "InputSpec",
    "OutputSpec",
    "parse_param_docs",
    "shortest_unique_paths",
    "type_label",
    "document_notes",
    "source_param_docs",
    "source_params",
    "SourceParam",
    "DocumentNotes",
    "KeyNote",
    "ScopeNote",
    "get_configurable_attrs",
    "to_pydantic",
    "confluid_class_of",
    "default_scopes",
    "discover_dimension_values",
    "discover_boolean_scopes",
    "discover_dimensions",
    "accepts_key",
    "accepts_broadcast",
    "accepts_any_key",
    "declares_key",
    "ValidationMode",
    "ValidationPolicy",
    "get_policy",
    "set_policy",
    "reset_policy",
    "validate_model",
    "sanitize_schema",
]

if TYPE_CHECKING:
    from confluid.pydantic_export import confluid_class_of, to_pydantic

# Names served lazily from ``confluid.pydantic_export`` (requires the
# ``confluid[pydantic]`` extra) — see the module docstring.
_PYDANTIC_EXPORTS = ("to_pydantic", "confluid_class_of")


def __getattr__(name: str) -> Any:
    if name in _PYDANTIC_EXPORTS:
        try:
            from confluid import pydantic_export
        except ModuleNotFoundError as exc:
            if exc.name in ("pydantic", "annotated_types"):
                raise ImportError(
                    f"confluid.{name} requires pydantic, which is an optional dependency — "
                    "install the extra: pip install 'confluid[pydantic]'"
                ) from exc
            raise
        return getattr(pydantic_export, name)
    raise AttributeError(f"module 'confluid' has no attribute {name!r}")
