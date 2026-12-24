#!/usr/bin/env -S uv run --no-project --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""
Offline LoRA/DPO fine-tuning template for akshar VerifiedGold preference datasets.

Safety invariants (always enforced before any training or dry-run exit 0):
  1. Hard license allowlist: ONLY `synthetic` and `public_domain` records are permitted.
     Any `private`, `restricted_local`, missing, or unknown `license_tag` aborts non-zero.
  2. Zero-leak split hygiene: every record must declare `document_sha256` and `split`
     (`train` | `val` | `test`), and no `document_sha256` may appear in more than one split.
  3. Zero PII in logs: diagnostics never print raw document/scan text.

Examples:
  # Validate a dataset offline (no torch/GPU required):
  uv run --no-project --script scripts/train_dpo_lora.py --dry-run --input metadata.jsonl

  # Run built-in positive and negative validation tests:
  uv run --no-project --script scripts/train_dpo_lora.py --self-test

  # Offline GPU training (requires optional deps installed in a GPU environment):
  uv run --with torch --with transformers --with peft --with trl --with datasets \
      scripts/train_dpo_lora.py --input metadata.jsonl --model <base-model-id> --output-dir ./out-lora
"""

from __future__ import annotations

import argparse
import json
import sys
import tempfile
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ALLOWED_LICENSES: frozenset[str] = frozenset({"synthetic", "public_domain"})
FORBIDDEN_DOMAINS: frozenset[str] = frozenset({"private", "restricted_local"})
ALLOWED_SPLITS: frozenset[str] = frozenset({"train", "val", "test"})
REQUIRED_TEXT_FIELDS: tuple[str, ...] = ("prompt", "chosen_text", "rejected_text")


class DatasetValidationError(ValueError):
    """Raised when a metadata JSONL dataset violates schema, license, or split invariants."""


@dataclass(frozen=True)
class DatasetSummary:
    total_records: int
    split_counts: dict[str, int]
    license_counts: dict[str, int]
    unique_documents: int
    with_image_path: int
    mean_edit_distance: float | None

    def to_dict(self) -> dict[str, Any]:
        return {
            "total_records": self.total_records,
            "split_counts": self.split_counts,
            "license_counts": self.license_counts,
            "unique_documents": self.unique_documents,
            "with_image_path": self.with_image_path,
            "mean_edit_distance": self.mean_edit_distance,
        }


def validate_dataset(input_path: Path) -> tuple[list[dict[str, Any]], DatasetSummary]:
    if not input_path.is_file():
        raise DatasetValidationError(f"Input file does not exist: {input_path}")

    records: list[dict[str, Any]] = []
    split_counts: Counter[str] = Counter()
    license_counts: Counter[str] = Counter()
    doc_to_split: dict[str, str] = {}
    with_image = 0
    edit_distances: list[float] = []

    with input_path.open("r", encoding="utf-8") as fh:
        for line_no, raw_line in enumerate(fh, start=1):
            line = raw_line.strip()
            if not line:
                continue
            try:
                rec = json.loads(line)
            except json.JSONDecodeError as exc:
                raise DatasetValidationError(f"Line {line_no}: invalid JSON ({exc.msg})") from exc

            if not isinstance(rec, dict):
                raise DatasetValidationError(f"Line {line_no}: expected JSON object")

            license_tag = rec.get("license_tag")
            if not isinstance(license_tag, str) or license_tag.strip() not in ALLOWED_LICENSES:
                got = repr(license_tag)
                raise DatasetValidationError(
                    f"Line {line_no}: forbidden or missing license_tag={got} "
                    f"(allowed: {sorted(ALLOWED_LICENSES)})"
                )
            license_tag = license_tag.strip()

            doc_domain = rec.get("doc_domain")
            if isinstance(doc_domain, str) and doc_domain.strip() in FORBIDDEN_DOMAINS:
                raise DatasetValidationError(
                    f"Line {line_no}: forbidden doc_domain={doc_domain.strip()!r} "
                    "cannot enter public/training exports"
                )

            doc_sha = rec.get("document_sha256")
            if not isinstance(doc_sha, str) or len(doc_sha.strip()) < 8:
                raise DatasetValidationError(
                    f"Line {line_no}: missing or invalid document_sha256 (min 8 chars)"
                )
            doc_sha = doc_sha.strip().lower()

            split = rec.get("split")
            if not isinstance(split, str) or split.strip() not in ALLOWED_SPLITS:
                raise DatasetValidationError(
                    f"Line {line_no}: invalid or missing split={split!r} "
                    f"(allowed: {sorted(ALLOWED_SPLITS)})"
                )
            split = split.strip()

            prev_split = doc_to_split.get(doc_sha)
            if prev_split is not None and prev_split != split:
                raise DatasetValidationError(
                    f"Line {line_no}: cross-split leak detected for "
                    f"document_sha256={doc_sha[:12]}... (seen in {prev_split!r} and {split!r})"
                )
            doc_to_split[doc_sha] = split

            for field in REQUIRED_TEXT_FIELDS:
                val = rec.get(field)
                if not isinstance(val, str) or not val.strip():
                    raise DatasetValidationError(
                        f"Line {line_no}: required string field {field!r} must be non-empty"
                    )

            image_path = rec.get("image_path")
            if image_path is not None:
                if not isinstance(image_path, str):
                    raise DatasetValidationError(
                        f"Line {line_no}: optional field 'image_path' must be a string"
                    )
                if image_path.strip():
                    with_image += 1

            dist = rec.get("normalized_edit_distance")
            if dist is not None:
                if not isinstance(dist, (int, float)) or isinstance(dist, bool):
                    raise DatasetValidationError(
                        f"Line {line_no}: 'normalized_edit_distance' must be numeric"
                    )
                dist_f = float(dist)
                if not (0.0 <= dist_f <= 1.0):
                    raise DatasetValidationError(
                        f"Line {line_no}: 'normalized_edit_distance'={dist_f} out of [0.0, 1.0]"
                    )
                edit_distances.append(dist_f)

            split_counts[split] += 1
            license_counts[license_tag] += 1
            records.append(rec)

    if not records:
        raise DatasetValidationError("Dataset is empty (0 valid JSONL records found)")

    mean_dist = sum(edit_distances) / len(edit_distances) if edit_distances else None
    summary = DatasetSummary(
        total_records=len(records),
        split_counts=dict(sorted(split_counts.items())),
        license_counts=dict(sorted(license_counts.items())),
        unique_documents=len(doc_to_split),
        with_image_path=with_image,
        mean_edit_distance=round(mean_dist, 4) if mean_dist is not None else None,
    )
    return records, summary


def run_dpo_lora_training(
    records: list[dict[str, Any]],
    model_id: str,
    output_dir: Path,
    epochs: float,
    learning_rate: float,
    lora_r: int,
    lora_alpha: int,
    beta: float,
) -> None:
    """Offline TRL DPOTrainer + PEFT LoRA entrypoint (imported lazily for --dry-run)."""
    try:
        import torch  # type: ignore[import-not-found]
        from datasets import Dataset  # type: ignore[import-not-found]
        from peft import LoraConfig  # type: ignore[import-not-found]
        from transformers import AutoModelForCausalLM, AutoTokenizer  # type: ignore[import-not-found]
        from trl import DPOConfig, DPOTrainer  # type: ignore[import-not-found]
    except ImportError as exc:
        raise RuntimeError(
            "GPU training dependencies are not installed "
            f"({exc.name}). Re-run with --dry-run for validation, or install "
            "torch, transformers, peft, trl, and datasets."
        ) from exc

    train_rows = [
        {
            "prompt": r["prompt"],
            "chosen": r["chosen_text"],
            "rejected": r["rejected_text"],
        }
        for r in records
        if r["split"] == "train"
    ]
    eval_rows = [
        {
            "prompt": r["prompt"],
            "chosen": r["chosen_text"],
            "rejected": r["rejected_text"],
        }
        for r in records
        if r["split"] == "val"
    ]
    if not train_rows:
        raise DatasetValidationError("No 'train' split records found for training")

    train_ds = Dataset.from_list(train_rows)
    eval_ds = Dataset.from_list(eval_rows) if eval_rows else None

    tokenizer = AutoTokenizer.from_pretrained(model_id)
    if tokenizer.pad_token is None:
        tokenizer.pad_token = tokenizer.eos_token

    dtype = torch.bfloat16 if torch.cuda.is_available() else torch.float32
    model = AutoModelForCausalLM.from_pretrained(model_id, torch_dtype=dtype)

    peft_config = LoraConfig(
        r=lora_r,
        lora_alpha=lora_alpha,
        lora_dropout=0.05,
        bias="none",
        task_type="CAUSAL_LM",
        target_modules=["q_proj", "k_proj", "v_proj", "o_proj"],
    )

    output_dir.mkdir(parents=True, exist_ok=True)
    training_args = DPOConfig(
        output_dir=str(output_dir),
        num_train_epochs=epochs,
        learning_rate=learning_rate,
        beta=beta,
        per_device_train_batch_size=1,
        gradient_accumulation_steps=8,
        eval_strategy="epoch" if eval_ds is not None else "no",
        save_strategy="epoch",
        logging_steps=10,
        report_to="none",
    )

    trainer = DPOTrainer(
        model=model,
        args=training_args,
        train_dataset=train_ds,
        eval_dataset=eval_ds,
        processing_class=tokenizer,
        peft_config=peft_config,
    )
    trainer.train()
    trainer.save_model(str(output_dir))
    tokenizer.save_pretrained(str(output_dir))


def _write_jsonl(path: Path, rows: list[dict[str, Any]]) -> None:
    with path.open("w", encoding="utf-8") as fh:
        for row in rows:
            fh.write(json.dumps(row, ensure_ascii=False) + "\n")


def _make_record(
    doc_sha: str,
    split: str,
    license_tag: str = "synthetic",
    doc_domain: str = "public_domain",
    dist: float = 0.25,
) -> dict[str, Any]:
    return {
        "document_sha256": doc_sha,
        "split": split,
        "license_tag": license_tag,
        "doc_domain": doc_domain,
        "image_path": f"crops/{doc_sha[:12]}.png",
        "prompt": "Transcribe this synthetic Devanagari line verbatim into UTF-8.",
        "chosen_text": "नेपाल सरकारको नमुना सूचना",
        "rejected_text": "नेपाल सरकारको नमुना सुचना",
        "normalized_edit_distance": dist,
    }


def run_self_test() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)

        # 1. Valid synthetic + public_domain dataset across disjoint splits.
        valid_path = root / "valid.jsonl"
        _write_jsonl(
            valid_path,
            [
                _make_record("a" * 64, "train", "synthetic", "public_domain", 0.2),
                _make_record("a" * 64, "train", "synthetic", "public_domain", 0.4),
                _make_record("b" * 64, "val", "public_domain", "public_domain", 0.3),
                _make_record("c" * 64, "test", "synthetic", "public_domain", 0.1),
            ],
        )
        records, summary = validate_dataset(valid_path)
        assert len(records) == 4
        assert summary.unique_documents == 3
        assert summary.split_counts == {"test": 1, "train": 2, "val": 1}

        # 2. Negative tests: private license, restricted_local license, cross-split leak,
        #    missing document_sha256, forbidden doc_domain, invalid schema.
        negative_cases: list[tuple[str, list[dict[str, Any]]]] = [
            (
                "private_license",
                [_make_record("d" * 64, "train", license_tag="private")],
            ),
            (
                "restricted_local_license",
                [_make_record("e" * 64, "train", license_tag="restricted_local")],
            ),
            (
                "forbidden_doc_domain",
                [_make_record("f" * 64, "train", license_tag="synthetic", doc_domain="private")],
            ),
            (
                "cross_split_sha256_leak",
                [
                    _make_record("1" * 64, "train", "synthetic"),
                    _make_record("1" * 64, "test", "synthetic"),
                ],
            ),
            (
                "missing_document_sha256",
                [{k: v for k, v in _make_record("2" * 64, "train").items() if k != "document_sha256"}],
            ),
            (
                "empty_chosen_text",
                [{**_make_record("3" * 64, "train"), "chosen_text": "   "}],
            ),
        ]

        for name, rows in negative_cases:
            path = root / f"{name}.jsonl"
            _write_jsonl(path, rows)
            try:
                validate_dataset(path)
            except DatasetValidationError:
                pass
            else:
                print(f"[self-test FAIL] Expected rejection for case: {name}", file=sys.stderr)
                return 1

    print("[self-test PASS] Validated positive case and 6 negative safety/hygiene cases.")
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Offline LoRA/DPO training pipeline with hard license & zero-leak split gates."
    )
    parser.add_argument("--input", type=Path, help="Path to HfPreferenceRecord v2 metadata.jsonl")
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate schema, license allowlist, and split hygiene without torch/GPU.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in positive and negative validation tests on synthetic temp JSONL.",
    )
    parser.add_argument("--model", type=str, default="", help="Base Hugging Face model ID (training mode).")
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=Path("./target/dpo-lora-out"),
        help="Output directory for LoRA adapter weights.",
    )
    parser.add_argument("--epochs", type=float, default=1.0)
    parser.add_argument("--learning-rate", type=float, default=5e-5)
    parser.add_argument("--lora-r", type=int, default=16)
    parser.add_argument("--lora-alpha", type=int, default=32)
    parser.add_argument("--beta", type=float, default=0.1)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)

    if args.self_test:
        return run_self_test()

    if args.input is None:
        print("Error: --input <metadata.jsonl> is required (or pass --self-test).", file=sys.stderr)
        return 2

    try:
        records, summary = validate_dataset(args.input)
    except DatasetValidationError as exc:
        print(f"[gate REJECT] {exc}", file=sys.stderr)
        return 1

    print(json.dumps({"gate": "pass", "summary": summary.to_dict()}, indent=2))
    if args.dry_run:
        return 0

    if not args.model.strip():
        print("Error: --model <base-model-id> is required when --dry-run is not set.", file=sys.stderr)
        return 2

    try:
        run_dpo_lora_training(
            records=records,
            model_id=args.model.strip(),
            output_dir=args.output_dir,
            epochs=args.epochs,
            learning_rate=args.learning_rate,
            lora_r=args.lora_r,
            lora_alpha=args.lora_alpha,
            beta=args.beta,
        )
    except (DatasetValidationError, RuntimeError) as exc:
        print(f"[train ERROR] {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
