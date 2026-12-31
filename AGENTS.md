# AGENTS.md — Contributor & AI Agent Engineering Policy

This document defines the non-negotiable standards for **both human contributors and AI coding agents** working on `akshar`. Read this before writing code, running tools, or opening a Pull Request.

---

## 1. Contributor & AI Ownership Policy (Core Rule)

- **AI is a tool — never an excuse, shield, or co-owner.** AI coding assistants and agents are welcome to help you explore, draft, refactor, and test code, but an AI never owns a commit or Pull Request.
- **100% human ownership and accountability:** The human contributor submitting a commit or PR takes full personal responsibility for every line of code, every test, every security or privacy implication, license compatibility, and every architectural decision.
- **You must understand what you submit:** Never open a PR containing code you cannot explain line-by-line during code review. Drive-by, unreviewed AI dumps will be closed without review.
- **Verify everything yourself before pushing:** Do not trust agent claims that "tests pass" or "clippy is clean" without running and confirming all required local checks yourself:
  ```bash
  cargo clippy --workspace --all-targets -- -D warnings
  cargo clippy -p akshar-web --target wasm32-unknown-unknown -- -D warnings
  cargo clippy -p akshar-web --features static-wasm --target wasm32-unknown-unknown -- -D warnings
  cargo test --workspace
  # Required for UI, Wasm, or WebMCP changes (against a running local server):
  uv run --script tests/e2e_chrome_webmcp.py --app-url http://127.0.0.1:8794
  ```
- **Transparent disclosure:** Briefly state in your PR description if an AI assistant or coding agent materially assisted and summarize how you personally reviewed and verified the changes.

---

## 2. Mandatory Signed Git Commits (`git commit -S`)

All commits on Pull Requests **MUST** be cryptographically signed (SSH or GPG) and verified on GitHub (`commit.verification.verified == true`). This requirement is enforced automatically in CI (`.github/workflows/privacy-guard.yml`) on every Pull Request.

Unsigned commits will fail CI until re-signed (e.g., `git rebase --exec 'git commit --amend --no-edit -S' main` and force-pushing your PR branch).

### Option A: SSH Commit Signing (Recommended)

1. Generate an Ed25519 key if you do not already have one:
   ```bash
   ssh-keygen -t ed25519 -C "you@example.com"
   ```
2. Configure Git to sign all commits automatically via SSH:
   ```bash
   git config --global gpg.format ssh
   git config --global user.signingkey ~/.ssh/id_ed25519.pub
   git config --global commit.gpgsign true
   ```
3. Register the public key in GitHub:
   - Open **GitHub → Settings → SSH and GPG keys → New SSH key**.
   - Set **Key type** to **Signing Key** (GitHub distinguishes *Authentication Keys* from *Signing Keys*; it must be added as a **Signing Key** for commits to be marked `Verified`).
   - Paste the contents of `~/.ssh/id_ed25519.pub`.
4. Confirm locally:
   ```bash
   git commit -S -m "your commit message"
   git log --show-signature -1
   ```

### Option B: GPG Commit Signing

1. List an existing GPG secret key (or create one with `gpg --full-generate-key`):
   ```bash
   gpg --list-secret-keys --keyid-format=long
   ```
2. Export the public key and add it in **GitHub → Settings → SSH and GPG keys → New GPG key**:
   ```bash
   gpg --armor --export <KEY_ID>
   ```
3. Configure Git to sign all commits automatically via GPG:
   ```bash
   git config --global gpg.format openpgp
   git config --global user.signingkey <KEY_ID>
   git config --global commit.gpgsign true
   ```
4. Ensure `git config user.email` matches a verified email address on your GitHub account.

---

## 3. Non-Negotiable Engineering & Architecture Rules

These rules apply equally to human contributors and automated coding agents:

1. **100% Pure Rust (`edition = "2024"`, MSRV `1.92+`):**
   - Zero Node.js, npm, Vite, TypeScript, `pdf.js`, Poppler, MuPDF, Ghostscript, OpenSSL, Tesseract, or Python in production crates.
   - Keep the entire runtime stack pure Rust: `lopdf` + `pdf-extract` (extraction), `hayro` (PDF rasterization), `krilla` + `rustybuzz` (PDF export & Devanagari shaping), `leptos` CSR (Wasm UI), `axum` + `rusqlite` bundled (server), and `rustls` (TLS).
   - Do not introduce `unsafe` code unnecessarily, and preserve `#![forbid(unsafe_code)]` where used.

2. **Python Tooling via `uv` Only:**
   - Python is strictly restricted to development/testing tooling:
     - `#[cfg(test)]` differential oracles (`crates/akshar-transcode/tests/python_oracle.rs` with `npttf2utf`, `crates/akshar-pdf/tests/pymupdf_oracle.rs` with `pymupdf`),
     - the headless Chrome CDP + WebMCP E2E harness (`uv run --script tests/e2e_chrome_webmcp.py`), and
     - the repository privacy guard (`.githooks/privacy_check.py`).
   - Always invoke and author Python scripts using [`uv`](https://docs.astral.sh/uv/) with PEP 723 `# /// script` headers. Never require ad-hoc global `pip install`.

3. **Dual-Target Fidelity (Native Server & Static Browser Wasm):**
   - `akshar` ships in two first-class deployment modes:
     - **Standalone native CLI & local server:** `cargo xtask build-release`
     - **Zero-backend browser Wasm bundle (GitHub Pages at `https://nextdoorhacker.com/akshar/`):** `cargo xtask build-static --public-url /akshar/`
   - Every change touching shared types, PDF parsing/rendering/export, LLM config, or `akshar-web` must keep **both** targets compiling cleanly with zero warnings and working without regressions. Never leak native-only APIs (`std::fs`, `tokio::net`, `rusqlite`) into `wasm32-unknown-unknown` builds.

4. **Strict Privacy & Zero-PII Policy:**
   - Use **synthetic or public-domain Nepali fixtures only** (e.g., synthetic Nepal Rajpatra / NRB / NKP templates).
   - **Never commit** `.pdf`, `.sqlite*`, `.db`, `akshar-data/`, `corpus-cache/`, `.env*`, API keys, bearer tokens, private keys, personal legal deeds/documents, local machine home paths, or private Tailscale hostnames.
   - Activate the repository's Git hooks immediately after cloning:
     ```bash
     git config core.hooksPath .githooks
     ```
   - Never bypass `.githooks/pre-commit` or `.githooks/pre-push` (`--no-verify` is prohibited).

5. **Dual Licensing & Third-Party Attribution:**
   - All project code is dual-licensed under **`MIT OR Apache-2.0`**.
   - Preserve **`SIL Open Font License 1.1` (`OFL-1.1`)** attribution for bundled Noto fonts (`assets/fonts/OFL.txt`) and **`MIT`** attribution for `npttf2utf` / `UnicodeToPreeti` mapping tables (`THIRD_PARTY_NOTICES.md`).
   - Do not copy GPL/AGPL code or unattributed third-party assets into the repository.

---

## 4. Quick Workspace Map

| Path | Role |
| :--- | :--- |
| `crates/akshar-types` | Shared domain types (`LegacyFont`, `BBox`, `BlockStyle`, `ConfidenceReport`, API DTOs) and `nepdate` (`BS → AD`) date extraction. |
| `crates/akshar-transcode` | Legacy Nepali TTF → Unicode transcoder (`Preeti`, `Kantipur`, `Fontasy Himali TT`, `Sagarmatha`, `Kanchan`, `PCS NEPALI`), PUA `U+F0xx` normalization, reverse `unicode_to_preeti`, Romanized IME, Confidence Linter, fuzzy search, `proptest` invariants, and `npttf2utf` differential oracle. |
| `crates/akshar-pdf` | Pure-Rust PDF span/style extraction (`lopdf`, `pdf-extract`, `2 Tr` faux-bold), `hayro` PNG rendering & cropping, embedded TTF recovery, `krilla` + `rustybuzz` layout-preserving PDF export, and `PyMuPDF` differential oracle. |
| `crates/akshar-llm` | Optional BYOK AI client (OpenAI-compatible & Anthropic Messages APIs), dynamic model discovery, Vision OCR, typo cleanup, and legal translation prompts. |
| `crates/akshar-web` | Leptos 0.8 CSR Wasm SPA (Library Dashboard, Split-Pane Workbench, Scratchpad, Vim keymaps, WebMCP bridge in `src/webmcp.rs`) for both server-backed and `--features static-wasm` (IndexedDB) modes. |
| `crates/akshar-cli` | Standalone native binary embedding compiled Wasm assets (`rust-embed`) and Noto fonts, `axum` API server, bundled `rusqlite` FTS5 store, local `llama-server` manager, and batch `convert` CLI. |
| `xtask` | Pure-Rust build runner (`build-release`, `build-web`, `build-web-release`, `build-static --public-url ...`). |
| `tests/e2e_chrome_webmcp.py` | PEP 723 `uv` Chrome CDP + WebMCP end-to-end browser verification harness. |
| `.githooks/` | Repo-tracked `pre-commit`, `pre-push`, and `privacy_check.py` guardrails (preferring `uv`). |
| `docs/agents/pr-steward.md` | Agent-neutral runbook for watching or fixing up an open PR (CI, conflicts, review comments, what never to push or post). |
| `.github/workflows/` | CI pipelines: `privacy-guard.yml` (privacy scan + PR signed-commit enforcement) and `pages.yml` (static Wasm deploy to `https://nextdoorhacker.com/akshar/`). |

---

## 5. Verification Checklist

Run these commands locally before committing or opening a PR:

```bash
# 1. Privacy & secret guard (zero violations)
uv run --no-project --script .githooks/privacy_check.py --all-history

# 2. Strict Rust lints across native + both Wasm feature configurations
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p akshar-web --target wasm32-unknown-unknown -- -D warnings
cargo clippy -p akshar-web --features static-wasm --target wasm32-unknown-unknown -- -D warnings

# 3. Full Rust test suite (unit tests, proptest invariants, & uv-managed Python differential oracles)
cargo test --workspace

# 4. Dual-target build sanity checks (when touching UI, assets, or build plumbing)
cargo xtask build-static --public-url /akshar/
cargo xtask build-release

# 5. End-to-end Chrome CDP + WebMCP verification (when touching UI, Wasm, or server APIs)
# Start `./target/release/akshar serve --port 8794` in another terminal first:
uv run --script tests/e2e_chrome_webmcp.py --app-url http://127.0.0.1:8794
```

### Quick Rules for AI Coding Agents

- **Stay in scope:** Edit only the files relevant to your task; never touch unrelated formatting, lockfiles, or workflows without explicit instruction.
- **No fabricated verification:** Only report commands you actually executed and observed succeeding.
- **Respect privacy and signing rules:** Never introduce private paths/fixtures, never bypass `.githooks/`, and never commit or push unless explicitly instructed by the human owner.
- **Looking after an open PR:** Follow [`docs/agents/pr-steward.md`](docs/agents/pr-steward.md). Never put a link to your agent session or transcript in a commit, PR, comment, or file.
