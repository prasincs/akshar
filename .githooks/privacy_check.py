#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""
Repository privacy & secret guard for akshar.

Used by:
  - .githooks/pre-commit   (--staged)
  - .githooks/pre-push     (--pre-push)
  - .github/workflows/privacy-guard.yml (--all-history)

Hard-blocks (exit 1) commits or pushes that introduce:
  1. Blocked file extensions or runtime directories (.pdf, .sqlite*, .db, .env*,
     akshar-data/, corpus-cache/, .pem, .key, .docx, .xlsx, .csv, *secret*)
  2. High-risk API keys, tokens, or private key material
  3. Local machine home paths or private Tailscale hostnames
  4. Blocked personal/deed/private-infra tokens (matched via one-way SHA-256 hashes)
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import subprocess
import sys
from pathlib import PurePosixPath

ZERO_SHA = "0" * 40
HASH_SALT = "akshar-pg-v1:"

BLOCKED_DIRS = {
    "akshar-data",
    "corpus-cache",
}

BLOCKED_EXTENSIONS = {
    ".pdf",
    ".sqlite",
    ".sqlite3",
    ".sqlite-wal",
    ".sqlite-shm",
    ".db",
    ".db-wal",
    ".db-shm",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".docx",
    ".xlsx",
    ".csv",
    ".log",
}

BINARY_SKIP_CONTENT_EXTS = {
    ".ttf",
    ".otf",
    ".woff",
    ".woff2",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".ico",
    ".wasm",
}

# One-way salted SHA-256 digests of blocked personal, deed, and private-infra tokens.
BLOCKED_TOKEN_HASHES = {
    "4200515264b24a378845e376f9edec7cf862bedf8267461093ac66aef2f5c10e",
    "542f6ce821e3c276a4f05cb44a91afebd06c3be47c3a2481c9cf18db29bb47b8",
    "718444c8834b8ba4cd32ec0d66516202f3a8a15a7ef9969d24b1c8d3a3cae40c",
    "74e7a2531bfcf699ea9c755200bea1e19aa1b4d669dbef1e80a56ca363fe2b83",
    "5b6feb4c4df7328da782cfbb7acae41c1e8db7e13e019c62485f025e853ee6c9",
    "81b49dc3cc68719e4f91f490e1852c64fb7e0f9a545c4f43490edb37504c2ab7",
    "3fe9801a53610f6d98c24ba3d1dde454feef8ca8ae39d8c82988cdc2abf7eb26",
    "676d734247e5e113de74d479946f20982e8754119cb8ea754fdc36a8b4f2641c",
    "d0ff31ff9c7fa8cd8d1d705d8103fdca96ac41ecc553d6de5110df46f8185510",
    "70db0a89d2ddb4f343ecccab11c44e29ed90dfac6b1f61b4342713915907a88b",
    "965c0acd85e64fcbd3f31a43838b10e0339ca279433d7aef381f60efac999007",
    "29014568a63cbb8cfc63f1c234c6bfa4b13508d0ea471e74461f8f1e4e6f578b",
    "94fd8e4a6e75b938c716c89e853be2d3144bd97e8ad245e0a7f7162ab621021b",
    "693d5989da77fa117bf935a6dbf283e6bc22d522592319d139601fe18a9b82d8",
    "23a25819df6c4600dcf4d22b7ebbb25da2e62d45774dd83fb97c9a282ab45dc8",
    "1707c4adfd6bcdfe748e0ab3aad78ce93503c147b25960f82901d335798d6148",
    "d029472a095834c30ef0eac0337b29165f3bda5b1734109c2bfde8e056d6ba23",
}

# Build sensitive regexes dynamically so this guard script stays free of raw trigger literals.
_SLASH = chr(47)
CONTENT_REGEXES: list[tuple[str, re.Pattern[str]]] = [
    (
        "Provider API secret key",
        re.compile(r"\b" + "s" + "k" + r"-(?:proj-|ant-)?[A-Za-z0-9_-]{16,}"),
    ),
    (
        "Together API key",
        re.compile(r"\b" + "t" + "g" + "p" + r"_(?:v1_)?[A-Za-z0-9_-]{8,}"),
    ),
    (
        "GitHub token",
        re.compile(
            r"\b(?:"
            + "g" + "h" + "p" + "_"
            + "|"
            + "g" + "h" + "o" + "_"
            + "|"
            + "g" + "h" + "u" + "_"
            + "|"
            + "g" + "h" + "s" + "_"
            + "|"
            + "g" + "h" + "r" + "_"
            + ")[A-Za-z0-9]{20,}"
        ),
    ),
    (
        "GitHub fine-grained PAT",
        re.compile(r"\b" + "github" + "_" + "pat" + r"_[A-Za-z0-9_]{20,}"),
    ),
    (
        "AWS access key ID",
        re.compile(r"\b" + "AK" + "IA" + r"[0-9A-Z]{16}\b"),
    ),
    (
        "PEM private key block",
        re.compile(r"-----" + "BEGIN " + r"[A-Z0-9 ]*PRIVATE KEY" + r"-----"),
    ),
    (
        "Hardcoded Bearer credential",
        re.compile(r"\bBearer\s+[A-Za-z0-9._-]{24,}\b"),
    ),
    (
        "Local macOS home path",
        re.compile(re.escape(_SLASH + "Users" + _SLASH) + r"[A-Za-z0-9._-]+" + re.escape(_SLASH)),
    ),
    (
        "Local Linux home path",
        re.compile(re.escape(_SLASH + "home" + _SLASH) + r"[A-Za-z0-9._-]+" + re.escape(_SLASH)),
    ),
    (
        "Tailscale private hostname",
        re.compile(r"\b[a-zA-Z0-9.-]+\." + "ts" + r"\." + r"net\b", re.IGNORECASE),
    ),
    (
        "Private local service port",
        re.compile(r":84" + r"52\b"),
    ),
]

TOKEN_SPLIT_RE = re.compile(r"[A-Za-z0-9]+|[\u0900-\u097F]+")
COMPOUND_TOKEN_RE = re.compile(r"[A-Za-z0-9_-]+|[\u0900-\u097F]+")


def hash_token(token: str) -> str:
    return hashlib.sha256((HASH_SALT + token.lower()).encode("utf-8")).hexdigest()


def check_path(rel_path: str) -> list[str]:
    violations: list[str] = []
    p = PurePosixPath(rel_path)
    parts_lower = [part.lower() for part in p.parts]
    for d in BLOCKED_DIRS:
        if d in parts_lower:
            violations.append(f"blocked directory '{d}/' in path '{rel_path}'")

    name_lower = p.name.lower()
    if name_lower == ".env" or name_lower.startswith(".env."):
        violations.append(f"blocked environment file '{rel_path}'")

    if "secret" in name_lower:
        violations.append(f"blocked secret-named file '{rel_path}'")

    for ext in BLOCKED_EXTENSIONS:
        if name_lower.endswith(ext):
            violations.append(f"blocked file extension '{ext}' in '{rel_path}'")
            break

    # Also check path segments against hashed PII/private tokens
    for tok in set(TOKEN_SPLIT_RE.findall(rel_path) + COMPOUND_TOKEN_RE.findall(rel_path)):
        if hash_token(tok) in BLOCKED_TOKEN_HASHES:
            violations.append(f"blocked private identifier in file path '{rel_path}'")
            break

    return violations


def check_text(label: str, text: str) -> list[str]:
    violations: list[str] = []
    for lineno, line in enumerate(text.splitlines(), 1):
        for rule_name, pattern in CONTENT_REGEXES:
            if pattern.search(line):
                violations.append(f"{label}:{lineno}: matched {rule_name}")

        words = TOKEN_SPLIT_RE.findall(line)
        compounds = COMPOUND_TOKEN_RE.findall(line)
        candidates = set(words) | set(compounds)
        for idx in range(len(words) - 1):
            candidates.add(f"{words[idx]} {words[idx + 1]}")

        for tok in candidates:
            if hash_token(tok) in BLOCKED_TOKEN_HASHES:
                violations.append(f"{label}:{lineno}: matched blocked private/PII token hash")
                break

    return violations


def git_bytes(args: list[str]) -> bytes:
    return subprocess.check_output(["git", *args])


def git_text(args: list[str]) -> str:
    return subprocess.check_output(["git", *args], text=True, errors="replace")


def is_binary_skip(rel_path: str) -> bool:
    name_lower = PurePosixPath(rel_path).name.lower()
    return any(name_lower.endswith(ext) for ext in BINARY_SKIP_CONTENT_EXTS)


def scan_blob(ref_spec: str, rel_path: str) -> list[str]:
    violations = check_path(rel_path)
    if is_binary_skip(rel_path):
        return violations
    try:
        raw = git_bytes(["show", f"{ref_spec}:{rel_path}"])
    except subprocess.CalledProcessError:
        return violations
    if b"\x00" in raw[:8192]:
        return violations
    text = raw.decode("utf-8", errors="replace")
    violations.extend(check_text(f"{ref_spec}:{rel_path}" if ref_spec else rel_path, text))
    return violations


def scan_staged() -> list[str]:
    out = git_text(["diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z"])
    paths = [p for p in out.split("\x00") if p]
    violations: list[str] = []
    for rel_path in paths:
        violations.extend(scan_blob("", rel_path))
    return violations


def scan_commit(commit_sha: str) -> list[str]:
    violations: list[str] = []
    # Scan commit message (skip Git author/committer headers so GitHub's synthetic PR
    # merge commits using public GitHub display names do not trigger false positives).
    msg = git_text(["show", "-s", "--format=%B", commit_sha])
    violations.extend(check_text(f"commit-msg({commit_sha[:8]})", msg))

    out = git_text(
        ["diff-tree", "--no-commit-id", "--name-only", "-r", "--root", "--diff-filter=ACMR", "-z", commit_sha]
    )
    paths = [p for p in out.split("\x00") if p]
    for rel_path in paths:
        violations.extend(scan_blob(commit_sha, rel_path))
    return violations


def scan_head_tree() -> list[str]:
    violations: list[str] = []
    out = git_text(["ls-tree", "-r", "--name-only", "-z", "HEAD"])
    paths = [p for p in out.split("\x00") if p]
    for rel_path in paths:
        violations.extend(scan_blob("HEAD", rel_path))
    return violations


def scan_all_history() -> list[str]:
    violations: list[str] = []
    commits = [c for c in git_text(["rev-list", "--all"]).splitlines() if c.strip()]
    for sha in commits:
        violations.extend(scan_commit(sha))
    violations.extend(scan_head_tree())
    return violations


def scan_pre_push() -> list[str]:
    violations: list[str] = []
    commits_to_scan: list[str] = []

    if not sys.stdin.isatty():
        stdin_data = sys.stdin.read()
        for line in stdin_data.splitlines():
            parts = line.strip().split()
            if len(parts) != 4:
                continue
            _local_ref, local_sha, _remote_ref, remote_sha = parts
            if local_sha == ZERO_SHA:
                continue
            if remote_sha == ZERO_SHA:
                revs = git_text(["rev-list", local_sha, "--not", "--remotes"]).splitlines()
                if not revs:
                    revs = [local_sha]
            else:
                revs = git_text(["rev-list", f"{remote_sha}..{local_sha}"]).splitlines()
            commits_to_scan.extend(r for r in revs if r.strip())

    if commits_to_scan:
        seen: set[str] = set()
        for sha in commits_to_scan:
            if sha not in seen:
                seen.add(sha)
                violations.extend(scan_commit(sha))
    else:
        # Fallback when invoked directly outside git push stdin: verify HEAD and any unpushed commits.
        try:
            unpushed = git_text(["rev-list", "HEAD", "--not", "--remotes"]).splitlines()
        except subprocess.CalledProcessError:
            unpushed = []
        for sha in unpushed:
            if sha.strip():
                violations.extend(scan_commit(sha.strip()))
        violations.extend(scan_head_tree())

    return violations


def main() -> int:
    parser = argparse.ArgumentParser(description="akshar privacy & secret guard")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--staged", action="store_true", help="Scan staged index changes (pre-commit)")
    mode.add_argument("--pre-push", action="store_true", help="Scan commits being pushed (pre-push)")
    mode.add_argument("--all-history", action="store_true", help="Scan full git history and HEAD tree (CI)")
    args = parser.parse_args()

    # Ensure we run from git repository root
    repo_root = git_text(["rev-parse", "--show-toplevel"]).strip()
    os.chdir(repo_root)

    if args.staged:
        violations = scan_staged()
    elif args.pre_push:
        violations = scan_pre_push()
    else:
        violations = scan_all_history()

    if violations:
        sys.stderr.write("\n[akshar privacy-guard] BLOCKED: private data, secret, or forbidden artifact detected!\n")
        for v in violations[:50]:
            sys.stderr.write(f"  - {v}\n")
        if len(violations) > 50:
            sys.stderr.write(f"  ... and {len(violations) - 50} more violation(s)\n")
        sys.stderr.write(
            "\nRemove the sensitive content/file before committing or pushing.\n"
        )
        return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
