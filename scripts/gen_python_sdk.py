#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "datamodel-code-generator>=0.26",
# ]
# ///
"""Regenerate `bindings/python/akshar_sdk/models.py` from Rust JSON Schema.

Rust (`crates/akshar-types`) is the single source of truth:
  1. Export Draft-07 JSON Schema:
       cargo test -p akshar-types --features schema-export
  2. Generate stdlib `typing.TypedDict` + `Literal`/`Enum` Python models (zero runtime deps):
       uv run --script scripts/gen_python_sdk.py
"""

from __future__ import annotations

import pathlib
import subprocess
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
SCHEMA_PATH = REPO_ROOT / "bindings" / "python" / "schema" / "akshar_types.schema.json"
MODELS_PATH = REPO_ROOT / "bindings" / "python" / "akshar_sdk" / "models.py"


def main() -> int:
    if not SCHEMA_PATH.exists():
        print(
            f"Missing {SCHEMA_PATH}. Run: cargo test -p akshar-types --features schema-export",
            file=sys.stderr,
        )
        return 1

    MODELS_PATH.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        "datamodel-codegen",
        "--input",
        str(SCHEMA_PATH),
        "--input-file-type",
        "jsonschema",
        "--output",
        str(MODELS_PATH),
        "--output-model-type",
        "typing.TypedDict",
        "--target-python-version",
        "3.11",
        "--use-standard-collections",
        "--use-union-operator",
        "--disable-timestamp",
        "--enum-field-as-literal",
        "all",
    ]
    subprocess.run(cmd, check=True)
    print(f"Generated {MODELS_PATH} ({MODELS_PATH.stat().st_size:,} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
