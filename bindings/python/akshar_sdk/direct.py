"""Direct in-process Python API backed by the native Rust `akshar_native` extension (PyO3).

Zero HTTP, zero server, and zero outbound calls. Reuses the exact same generated
`akshar_sdk.models` TypedDict contracts as `AksharClient`.

Build & install the native extension with:
    uv tool run maturin develop --manifest-path crates/akshar-py/Cargo.toml
    # Add `--features pdf` to enable `extract_pdf()`
"""

from __future__ import annotations

import json
from typing import Any, Literal, cast

from . import models

GrammarMode = Literal["off", "editorial", "strict"]


def _load_native() -> Any:
    try:
        import akshar_native  # type: ignore[import-not-found]
    except ImportError as exc:
        raise ImportError(
            "Direct in-process mode requires the `akshar-native` PyO3 extension. "
            "Install it with: uv tool run maturin develop --manifest-path crates/akshar-py/Cargo.toml"
        ) from exc
    return akshar_native


def version() -> str:
    return cast(str, _load_native().version())


def transcode(text: str, font: models.LegacyFont | str = "Preeti") -> str:
    return cast(str, _load_native().transcode(text, font))


def transcode_mixed(text: str, font: models.LegacyFont | str = "Preeti") -> str:
    return cast(str, _load_native().transcode_mixed(text, font))


def unicode_to_preeti(text: str) -> str:
    return cast(str, _load_native().unicode_to_preeti(text))


def romanized_to_devanagari(text: str) -> str:
    return cast(str, _load_native().romanized_to_devanagari(text))


def lint_unicode_confidence(text: str) -> models.ConfidenceReport:
    raw = cast(str, _load_native().lint_unicode_confidence_json(text))
    return cast(models.ConfidenceReport, json.loads(raw))


def check_nepali_grammar(
    text: str, mode: GrammarMode = "editorial"
) -> dict[str, Any]:
    raw = cast(str, _load_native().check_nepali_grammar_json(text, mode))
    return cast(dict[str, Any], json.loads(raw))


def extract_bs_dates(text: str) -> list[models.BsDateMention]:
    raw = cast(str, _load_native().extract_bs_dates_json(text))
    return cast(list[models.BsDateMention], json.loads(raw))


def has_pdf_support() -> bool:
    return cast(bool, _load_native().has_pdf_support())


def extract_pdf(pdf_bytes: bytes) -> dict[str, Any]:
    raw = cast(str, _load_native().extract_pdf_json(pdf_bytes))
    return cast(dict[str, Any], json.loads(raw))
