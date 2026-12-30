"""Direct in-process Python API backed by the native Rust `akshar_native` extension (PyO3).

Zero HTTP, zero server, and zero outbound calls. Reuses the exact same generated
`akshar_sdk.models` TypedDict contracts as `AksharClient`.

Build & install the native extension with:
    uv tool run maturin develop --features pdf --manifest-path crates/akshar-py/Cargo.toml
Or install prebuilt zero-Rust wheels from GitHub Releases (`pip-links.html`).
"""

from __future__ import annotations

import json
from typing import Any, Literal, TypedDict, cast

from . import models

GrammarMode = Literal["off", "editorial", "strict"]


class DetectedFont(TypedDict):
    font: models.LegacyFont
    tier: models.FontResolutionTier


AksharaErrorKind = Literal[
    "whitespace_split",
    "matra_order",
    "conjunct_halant",
    "reph_r",
    "nukta_bindu",
    "digit_script",
    "latin_mistranscode",
    "consonant_vowel",
    "punctuation_other",
]


class AksharaErrorTaxonomy(TypedDict):
    total_edits: int
    whitespace_split: int
    matra_order: int
    conjunct_halant: int
    reph_r: int
    nukta_bindu: int
    digit_script: int
    latin_mistranscode: int
    consonant_vowel: int
    punctuation_other: int
    transpositions: int
    dominant_kind: AksharaErrorKind | None


def _load_native() -> Any:
    try:
        import akshar_native  # type: ignore[import-not-found]
    except ImportError as exc:
        raise ImportError(
            "Direct in-process mode requires the `akshar-native` PyO3 extension. "
            "Install prebuilt wheels via GitHub Releases (`pip-links.html`) or build from source with: "
            "uv tool run maturin develop --features pdf --manifest-path crates/akshar-py/Cargo.toml"
        ) from exc
    return akshar_native


def version() -> str:
    return cast(str, _load_native().version())


def detect_font(text: str, font_name: str | None = None) -> DetectedFont:
    """Auto-detect legacy Nepali font (or Unicode/Latin) using akshar's 3-tier resolver."""
    raw = cast(str, _load_native().detect_font_json(text, font_name))
    return cast(DetectedFont, json.loads(raw))


def transcode(text: str, font: models.LegacyFont | str | None = None) -> str:
    """Transcode legacy Nepali TTF text to Unicode. Auto-detects font when `font=None`."""
    return cast(str, _load_native().transcode(text, font))


def transcode_mixed(text: str, font: models.LegacyFont | str | None = None) -> str:
    """Transcode mixed legacy Nepali + English text. Auto-detects font when `font=None`."""
    return cast(str, _load_native().transcode_mixed(text, font))


def unicode_to_preeti(text: str) -> str:
    return cast(str, _load_native().unicode_to_preeti(text))


def romanized_to_devanagari(text: str) -> str:
    return cast(str, _load_native().romanized_to_devanagari(text))


def convert_bijoy(text: str) -> str:
    """Convert legacy Bijoy / SutonnyMJ ASCII Bangla text to Unicode Bengali."""
    return cast(str, _load_native().convert_bijoy(text))


def convert_bijoy_mixed(text: str) -> str:
    """Convert Bijoy / SutonnyMJ text while skipping plain English or Unicode Bengali."""
    return cast(str, _load_native().convert_bijoy_mixed(text))


def looks_like_bijoy(text: str) -> bool:
    return cast(bool, _load_native().looks_like_bijoy(text))


def has_bengali_unicode(text: str) -> bool:
    return cast(bool, _load_native().has_bengali_unicode(text))


def scan_bijoy_unmapped(text: str) -> dict[str, int]:
    """Return counts of suspicious unmapped Bijoy bytes remaining after conversion."""
    raw = cast(str, _load_native().scan_bijoy_unmapped_json(text))
    return cast(dict[str, int], json.loads(raw))


KannadaFont = Literal["nudi", "baraha", "kuvempu", "unicode"]


def convert_kannada(text: str, font: KannadaFont | str | None = None) -> str:
    """Convert legacy Kannada (Nudi / Baraha / Kuvempu) text to Unicode Kannada."""
    return cast(str, _load_native().convert_kannada(text, font))


def convert_kannada_mixed(text: str, font: KannadaFont | str | None = None) -> str:
    """Convert legacy Kannada text while skipping plain English or Unicode Kannada."""
    return cast(str, _load_native().convert_kannada_mixed(text, font))


def looks_like_kannada_legacy(text: str) -> bool:
    return cast(bool, _load_native().looks_like_kannada_legacy(text))


def has_kannada_unicode(text: str) -> bool:
    return cast(bool, _load_native().has_kannada_unicode(text))


def scan_kannada_unmapped(text: str) -> dict[str, int]:
    """Return counts of suspicious unmapped Kannada legacy bytes remaining after conversion."""
    raw = cast(str, _load_native().scan_kannada_unmapped_json(text))
    return cast(dict[str, int], json.loads(raw))


ScriptMode = Literal["nepali", "bangla", "kannada"]


def should_convert(
    text: str, script: ScriptMode = "nepali", font_hint: bool | None = None
) -> bool:
    """Decide whether `text` should be transcoded for the given `script` mode.

    Supported `script` values include `"nepali"` (default), `"bangla"`, and `"kannada"`
    (aliases: `"ne"`, `"preeti"`, `"bn"`, `"bengali"`, `"bijoy"`, `"kn"`, `"nudi"`,
    `"baraha"`, `"kuvempu"`). When `font_hint` is `None`, heuristic detection checks
    script-specific legacy byte markers.
    """
    return cast(
        bool, _load_native().should_convert(text, script, font_hint)
    )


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


def classify_akshara_errors(expected: str, parsed: str) -> AksharaErrorTaxonomy:
    """Classify Devanagari akshara-level edits between expected and parsed/decoded text."""
    raw = cast(str, _load_native().classify_akshara_errors_json(expected, parsed))
    return cast(AksharaErrorTaxonomy, json.loads(raw))


def extract_pdf(pdf_bytes: bytes) -> dict[str, Any]:
    raw = cast(str, _load_native().extract_pdf_json(pdf_bytes))
    return cast(dict[str, Any], json.loads(raw))
