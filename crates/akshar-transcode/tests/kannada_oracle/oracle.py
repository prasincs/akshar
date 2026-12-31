#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""Test-only oracle: read glyph codes with the upstream reference reader (kle.py).

usage: oracle.py NUDI_TABLE.tsv   (JSON lines on stdin: {"codes": [80, 192]} -> {"text": "..."})
"""

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import kle  # noqa: E402


def load(tsv: Path) -> kle.Table:
    entries = []
    for line in tsv.read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#"):
            continue
        codes, kind, value, prefer = (line.split("\t") + ["", ""])[:4]
        entry = {"codes": codes.split(" "), "kind": kind, "value": value}
        if prefer:
            entry["prefer"] = prefer
        entries.append(entry)
    return kle.Table({"id": "nudi", "entries": entries})


def main() -> None:
    table = load(Path(sys.argv[1]))
    for line in sys.stdin:
        text = kle.read(json.loads(line)["codes"], table).text
        print(json.dumps({"text": text}), flush=True)


if __name__ == "__main__":
    main()
