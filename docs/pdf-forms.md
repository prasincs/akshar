# Fill and print a PDF

Open **Fill PDF** in Akshar to add answers to an existing form. The editor automatically places editable answer boxes where it recognizes blanks, and lets you draw any missing fields. It keeps the original pages and adds a separate text layer, including shaped Nepali text. Printed forms and scanned PDFs can be filled without interactive PDF fields.

## Browser workflow

1. Open **Fill PDF** (`/fill`) and drop a PDF onto the page, or choose a file.
2. Review the automatically placed fields. Akshar looks for printed blanks, ruled lines, empty boxes, and supported table cells. Move, resize, or delete suggestions that do not match the form.
3. Select a field and enter its answer. Leave its text empty to keep that part of the form blank.
4. Choose **Add text** where detection missed a blank. Click to place a default box, or drag across the answer area to set its size. Position and size can also be changed in the field settings. Adjust the font size and text color as needed; blue is the default.
5. Choose **Preview** to check the fit and see the filled PDF. Review each page, then choose **Download PDF**. **Print** opens the same export in the browser's PDF viewer.

Compact fields start with a smaller font, between 6 and 12 points, based on their height. You can change that size. Preview and export still check whether the actual shaped text fits; choosing an initial font size does not guarantee every answer will fit.

The page preview shows the original PDF beneath the editable answer boxes. Export adds selectable PDF text as a vector overlay while retaining the original page content and resources. Scanned page images remain part of the original PDF. Editor controls and selection outlines are excluded from the export.

This editor processes the selected file and answers locally in browser memory, in both the static and server-backed versions of Akshar. It does not upload the form to the server, call an AI service, or automatically save it in the document library. Download the completed PDF before closing or reloading the editor.

### Automatic placement and current limits

Suggestions identify possible places to type; they do not supply answers. Table detection recognizes supported grids made from stroked rules, closed line paths, or thin filled borders. It uses row and column labels to suggest empty cells and unused answer space beside a short label, while avoiding occupied cells and table headers. Compact row heights are preserved.

Detection is conservative and does not recognize every form. Decorative rules, fragmented text, unusual tables, or imperfect text mappings may need manual adjustment. Automatic line and box detection can be skipped for cropped, rotated, or scaled page geometry, with a warning. Scanned pages without a readable text layer support manual placement.

Signature, photograph, and similar manual areas should remain blank unless the user explicitly adds an ordinary text field there. The editor does not generate signatures or other personal marks.

This first version targets flat forms. Existing interactive PDF widgets are reported separately, and answers that overlap them are rejected because a widget's appearance can hide an added text layer. The editor does not change widget values or flatten them. Use a flat copy for that workflow.

Each answer must fit its rectangle. An overflow error identifies the field to resize or shorten; export does not silently move the answer onto another page. Preview and review the exported PDF before printing it.

### Shared selection geometry

Manual field drawing reuses the redaction workspace's normalized coordinate mapping and pointer-aware rectangle selection helpers. Drag cancellation and pointer capture are handled by the shared selection logic. Only that interaction geometry is reused: completed answers are exported through the PDF text-overlay engine, while redaction's blackout and cropped-PNG export remain separate.

## Synthetic example

Generate a fictional form and a filled example locally:

```bash
cargo run -p akshar-pdf --example form_fill_demo -- target/form-fill-demo
```

The example writes `synthetic-form.pdf`, `synthetic-answers.json`, `synthetic-filled.pdf`, and PNG previews under the chosen directory, plus JSON field suggestions and a fill report. It uses generic name, city, and notes fields, with the fictional values `Demo Applicant`, `Example City`, and `नमुना पाठ`. The form is marked as synthetic and is not an official application.

Drop the generated blank form into **Fill PDF** to try detection and manual editing. The generated PDFs are build artifacts; only their Rust generator and synthetic test data belong in Git.

## CLI and automation

The native CLI uses the same source-preserving fill engine:

```bash
akshar fill target/form-fill-demo/synthetic-form.pdf \
  --answers target/form-fill-demo/synthetic-answers.json \
  --output target/form-fill-demo/cli-filled.pdf \
  --report target/form-fill-demo/cli-report.json \
  --preview target/form-fill-demo/cli-first-page.png
```

`--output` and `--answers` are required. The optional JSON report lists filled field IDs, pages, rectangles, styles, and skipped field IDs without copying the typed answers. The optional PNG preview is the **first page only, at up to 144 DPI**; the output PDF includes every original page. Large previews use a lower DPI, targeting a longest edge of about 2,200 pixels. Pages that would still exceed 12 million pixels at the renderer's minimum 36 DPI are rejected before rasterization; omit `--preview` to export only the PDF and report.

Output directories must already exist. The PDF, report, and preview must use distinct, new paths. The command rejects existing destinations, including symlinks, and will not replace either input file. PDF validation, fill validation, report serialization, and preview rendering complete before any output is created. A filesystem error during writing can leave a newly created output file; existing files are never overwritten.

An answers file has this shape:

```json
{
  "fields": [
    {
      "id": "applicant-name",
      "page_number": 1,
      "rect": {
        "x": 160,
        "y": 120,
        "width": 260,
        "height": 28
      },
      "text": "नमुना आवेदक",
      "font_size_pt": 12,
      "color": "#0033CC"
    },
    {
      "id": "city",
      "page_number": 1,
      "rect": {
        "x": 160,
        "y": 170,
        "width": 260,
        "height": 28
      },
      "text": "Example City",
      "font_size_pt": 12,
      "color": "#0033CC"
    }
  ]
}
```

These coordinates are illustrative. Rectangles use points from the top-left of the displayed page, and page numbers start at `1`. Each field needs a unique ID. An empty `text` leaves the source unchanged in that field. Omitted `font_size_pt` and `color` default to `12` points and `#0033CC`.

The CLI runs locally without starting a server or creating a document database. `akshar fill` adds answers to the original PDF; `akshar convert --format pdf` remains the text-reconstruction export workflow.
