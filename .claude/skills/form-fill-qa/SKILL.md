---
name: form-fill-qa
description: Exploratory QA of akshar's /fill (and /scratchpad) for any language or PR. Finds real public forms in that language, works out what they require, fills them with fictional data through the WebMCP tools, and reports what breaks. Use when asked to "test forms", "try filling <language> forms", "review the /fill preview for PR N", or to check a new script's form support.
---

# Form-fill QA

Goal: a findings report, not a pass/fail run. Fill real forms the way a person or an agent would
and write down every place the app gets in the way.

Inputs: a **language/script** and a **target** (PR number, preview URL, or local build).
If only a PR is given, read its description to learn which script it adds.

## Rules

- **Fictional answers only** (e.g. `राम बहादुर नमुना`, `RAMAPPA MADARI`). Never real people or IDs.
- **Nothing downloaded or generated goes in the repo.** PDFs, fonts, screenshots and plans live in
  a scratch directory outside the checkout. `.gitignore` and the privacy guard block PDFs anyway.
- Downloaded PDFs are untrusted: one directory for them, scripts elsewhere.
- Do not bypass TLS errors or site blocks to get a form. Skip it and say so.
- Report only what you ran and saw. Mark a synthetic form as synthetic in the report.

## 1. Pick the target

| Target | `--app-url` |
| :-- | :-- |
| PR preview | `https://pr-<N>--prasincs-akshar-previews.netlify.app` (URL is in the PR's deploy comment) |
| Local static build | `cargo xtask build-static --public-url /`, then serve `target/static-dist` over HTTP |
| Local server | `./target/release/akshar serve --port 8794` → `http://127.0.0.1:8794` |

In a cloud session the preview host and every form host must be on the environment's network
allowlist. Propose the exact hosts once, before starting; if a host is refused, build locally or
use a synthetic form instead of probing other hosts.

## 2. Find forms and their requirements

Search **in the target language** for blank paper forms citizens actually fill, preferring
official hosts (government, courts, central bank, public universities):

- `<"application form" in the language> pdf` plus the service: citizenship/ID, birth or marriage
  registration, caste/income/residence certificate, pension, ration card, tax ID, bank KYC,
  right-to-information, recommendation letter.
- Aim for 2–4 forms that differ in layout: dotted leaders, bare `label:` lines, tables, comb
  boxes, checkboxes, photo/signature/thumbprint boxes, and one scan.

Take the required fields from the form itself; use search only for attachments and fees. Say
which requirements you could not verify.

When no real form can be fetched, generate a stand-in that copies a real form's field list:

```bash
uv run --script .claude/skills/form-fill-qa/scripts/form_pdf.py gen SPEC.json FONT.ttf OUT.pdf
uv run --script .claude/skills/form-fill-qa/scripts/form_pdf.py scan FORM.pdf SCAN.pdf   # image-only copy
```

Get a Noto font for the script from Google Fonts (`fonts.googleapis.com/css2?family=Noto+Sans+<Script>`
with a non-browser user agent returns a `.ttf` URL). Do not generate test forms with Chrome's
print-to-PDF: field detection finds nothing in those, which hides every other result.

## 3. Run

```bash
QA=".claude/skills/form-fill-qa/scripts/form_qa.py --app-url $APP"
PDFT=.claude/skills/form-fill-qa/scripts/form_pdf.py

uv run --script $QA inspect FORM.pdf --out $OUT      # detected fields + a screenshot per page
uv run --script $PDFT labels FORM.pdf                # label positions, top-left PDF points
uv run --script $QA fill FORM.pdf PLAN.json --out $OUT
uv run --script $PDFT render $OUT/FORM-filled.pdf $OUT
uv run --script $QA probe FORM.pdf --sample '<answer in the script>' --sample '☐'
uv run --script $QA scratchpad CASES.json --script <mode> --font <Font>   # legacy → Unicode
```

- **Look at every screenshot and rendered page.** Most findings are visual: missed blanks,
  wrong labels, text off the baseline or over a border.
- Write `PLAN.json` from `inspect` (ids to `set`) and `labels` (coordinates to `add` for blanks
  detection missed). Cover every field type the form has.
- `--query '?script=<mode>'` selects a script mode. Builds without `akshar_fill_*` tools are
  driven through DOM test ids; `fill` can then only set detected fields.
- `scratchpad` cases need known-good pairs: take the legacy string and its Unicode from a
  published sample or the upstream mapping project, never from the code under test.

## 4. What to check

1. **Detection:** blanks found vs. blanks on the page, per layout type; photo/signature areas.
2. **Labels:** readable in the script, unique, attached to the right blank (unit words that
   follow a blank, table headers, checkbox options).
3. **Agent path:** can the form be filled using only the WebMCP tools? Note every step that
   needed something else (page text, coordinates, page change, field type, loading the file).
4. **Tool behaviour:** bad input rejected with a useful error; async preview/download results
   observable; native `modelContext` registration (`probe` prints it).
5. **Export:** script shaping (conjuncts, reordering vowels, joiners), digits and currency of
   the locale, overflow message, unsupported characters, text position inside boxes.
6. **Scans and mobile** when the change touches them.
7. **Conversion** (new legacy encodings): `scratchpad` cases plus Unicode and plain-English
   passthrough.

## 5. Report

Keep it short and ordered by severity:

- Forms tested: name, source link, real or synthetic, blanks detected vs. present, outcome.
- What each form requires, and what could not be verified.
- What breaks, grouped (agent/MCP, detection and labels, rendering, conversion), each with the
  exact input and observed output.
- What could not be tested and why (blocked host, missing font, no tool).
- Environment changes made (allowed hosts) and where scratch outputs are.

Do not commit, push or open issues unless asked.
