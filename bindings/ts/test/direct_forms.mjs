import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  autofillFormFields,
  capabilities,
  classifyFormTemplate,
  fillPdf,
  initAkshar,
  inspectFormFields,
} from "../src/direct.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../../..");

function buildSyntheticOnePagePdf() {
  const objects = [
    "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
    "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
    "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << >> >>\nendobj\n",
    "4 0 obj\n<< /Length 42 >>\nstream\n0.2 w 72 700 m 320 700 l S\nendstream\nendobj\n",
  ];
  let body = "%PDF-1.4\n";
  const offsets = [0];
  for (const obj of objects) {
    offsets.push(Buffer.byteLength(body, "latin1"));
    body += obj;
  }
  const xrefPos = Buffer.byteLength(body, "latin1");
  body += `xref\n0 ${objects.length + 1}\n`;
  body += "0000000000 65535 f \n";
  for (let i = 1; i <= objects.length; i++) {
    body += `${String(offsets[i]).padStart(10, "0")} 00000 n \n`;
  }
  body += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefPos}\n%%EOF\n`;
  return new Uint8Array(Buffer.from(body, "latin1"));
}

const wasmBytes = fs.readFileSync(path.resolve(__dirname, "../wasm/akshar_wasm_bg.wasm"));
await initAkshar(wasmBytes);

// 1. Capabilities check
const caps = capabilities();
assert.ok(typeof caps.version === "string" && caps.version.length > 0, "version must be non-empty");
for (const required of [
  "inspect_form_fields",
  "classify_form_template",
  "autofill_form_fields",
  "fill_pdf",
]) {
  assert.ok(caps.capabilities.includes(required), `missing capability: ${required}`);
}

// 2. Form template classification
const classified = classifyFormTemplate(["Applicant Name", "Leave Type", "Department", "Supervisor"]);
assert.ok(classified && classified.kind === "leave_application", `unexpected classification: ${JSON.stringify(classified)}`);

// 3. Synthetic PDF form inspection
const pdfBytes = buildSyntheticOnePagePdf();
const inspection = inspectFormFields(pdfBytes);
assert.equal(inspection.pages.length, 1);
assert.equal(inspection.pages[0].width_pt, 612);
assert.equal(inspection.pages[0].height_pt, 792);

// 4. Autofill mapping
const demoProfile = {
  full_name: "Demo Applicant",
  designation: "Officer",
  department: "Admin",
  address: "Ward 1",
  phone: "9800000000",
  email: "demo@example.invalid",
  date: "2083-09-11",
  date_to: "2083-09-13",
  leave_type: "Casual",
  reason: "Synthetic test",
  account_no: "000-000",
  branch: "Demo",
  citizenship_no: "00-00-00",
  occupation: "Engineer",
  pan_no: "000000000",
  fiscal_year: "2083/84",
  invoice_no: "INV-001",
  item_description: "Sample",
  qty: "1",
  amount: "100.00",
  total: "100.00",
  notes: "Test",
};
const sampleSuggested = [
  {
    id: "f1",
    page_number: 1,
    rect: { x: 72, y: 74, width: 220, height: 18 },
    label: "Applicant Name",
    confidence: 0.9,
    source: "ruled_line",
    multiline: false,
  },
];
const mapped = autofillFormFields(sampleSuggested, demoProfile);
assert.equal(mapped.length, 1);
assert.equal(mapped[0].text, "Demo Applicant");

// 5. Fill PDF locally in Wasm (Devanagari + Latin, blue ink)
const fontDir = path.join(repoRoot, "assets/fonts");
const fonts = {
  devanagariRegular: new Uint8Array(fs.readFileSync(path.join(fontDir, "NotoSansDevanagari-Regular.ttf"))),
  devanagariBold: new Uint8Array(fs.readFileSync(path.join(fontDir, "NotoSansDevanagari-Bold.ttf"))),
  latinRegular: new Uint8Array(fs.readFileSync(path.join(fontDir, "NotoSans-Regular.ttf"))),
  latinBold: new Uint8Array(fs.readFileSync(path.join(fontDir, "NotoSans-Bold.ttf"))),
};
const outBytes = fillPdf(
  pdfBytes,
  {
    encoding: "unicode",
    fields: [
      {
        id: "f1",
        page_number: 1,
        rect: { x: 72, y: 74, width: 220, height: 14 },
        text: "नमूना नाम / Demo",
        font_size_pt: 10,
        color: "#0033CC",
      },
    ],
  },
  fonts,
);
assert.ok(outBytes instanceof Uint8Array && outBytes.length > pdfBytes.length, "filled PDF must grow");
assert.equal(Buffer.from(outBytes.slice(0, 5)).toString("latin1"), "%PDF-");

// 6. Verify filled PDF still has 1 page via inspectFormFields
const postInspection = inspectFormFields(outBytes);
assert.equal(postInspection.pages.length, 1);

console.log(
  `[PASS] @akshar/sdk/direct forms smoke test: version=${caps.version}, filled=${outBytes.length} bytes`,
);
