/**
 * Direct in-process WebAssembly integration for `@akshar/sdk/direct`.
 * Zero server, zero HTTP, zero outbound calls — runs 100% locally in
 * Node.js 18+, Deno, Bun, Vite, and browsers.
 */

import initWasm, * as wasm from "../wasm/akshar_wasm.js";

let _initPromise = null;

/**
 * Initialize the underlying WebAssembly module once (safe to call repeatedly).
 * Pass a custom URL / BufferSource / Response when loading from a custom path in Node or bundlers.
 * @param {RequestInfo | URL | Response | BufferSource | WebAssembly.Module} [moduleOrPath]
 */
export async function initAkshar(moduleOrPath) {
  if (!_initPromise) {
    _initPromise = initWasm(moduleOrPath ? { module_or_path: moduleOrPath } : undefined);
  }
  await _initPromise;
}

export function version() {
  return wasm.version();
}

/**
 * Return the exact SDK version and supported in-process capabilities.
 * @returns {import("./direct.d.ts").SdkCapabilities}
 */
export function capabilities() {
  return JSON.parse(wasm.capabilitiesJson());
}

/**
 * Auto-detect legacy Nepali font (or Unicode/Latin) using akshar's 3-tier resolver.
 * @param {string} text
 * @param {string} [fontName] Optional font-name hint (e.g. from PDF/DOCX metadata)
 * @returns {{ font: import("../generated/index.ts").LegacyFont, tier: import("../generated/index.ts").FontResolutionTier }}
 */
export function detectFont(text, fontName) {
  return JSON.parse(wasm.detectFontJson(text, fontName));
}

/**
 * Transcode legacy Nepali TTF text to Unicode. Auto-detects font when `font` is omitted or `"auto"`.
 * @param {string} text
 * @param {import("../generated/index.ts").LegacyFont | "auto" | string} [font]
 */
export function transcode(text, font) {
  return wasm.transcode(text, font);
}

/**
 * Transcode mixed legacy Nepali + English text. Auto-detects font when `font` is omitted or `"auto"`.
 * @param {string} text
 * @param {import("../generated/index.ts").LegacyFont | "auto" | string} [font]
 */
export function transcodeMixed(text, font) {
  return wasm.transcodeMixed(text, font);
}

/** @param {string} text */
export function unicodeToPreeti(text) {
  return wasm.unicodeToPreeti(text);
}

/** @param {string} text */
export function romanizedToDevanagari(text) {
  return wasm.romanizedToDevanagari(text);
}

/**
 * @param {string} text
 * @returns {import("../generated/index.ts").ConfidenceReport}
 */
export function lintUnicodeConfidence(text) {
  return JSON.parse(wasm.lintUnicodeConfidenceJson(text));
}

/**
 * @param {string} text
 * @param {"off" | "editorial" | "strict"} [mode]
 */
export function checkNepaliGrammar(text, mode = "editorial") {
  return JSON.parse(wasm.checkNepaliGrammarJson(text, mode));
}

/**
 * @param {string} text
 * @returns {import("../generated/index.ts").BsDateMention[]}
 */
export function extractBsDates(text) {
  return JSON.parse(wasm.extractBsDatesJson(text));
}

/** @param {string} text */
export function convertBijoy(text) {
  return wasm.convertBijoy(text);
}

/** @param {string} text */
export function convertBijoyMixed(text) {
  return wasm.convertBijoyMixed(text);
}

/** @param {string} text */
export function looksLikeBijoy(text) {
  return wasm.looksLikeBijoy(text);
}

/** @param {string} text */
export function hasBengaliUnicode(text) {
  return wasm.hasBengaliUnicode(text);
}

/**
 * @param {string} text
 * @returns {Record<string, number>}
 */
export function scanBijoyUnmapped(text) {
  return JSON.parse(wasm.scanBijoyUnmappedJson(text));
}

/**
 * Convert legacy Kannada text (`Nudi`, `Baraha`, `Kuvempu`, or `Unicode` pass-through).
 * @param {string} text
 * @param {import("./direct.d.ts").KannadaFont | string} [font]
 */
export function convertKannada(text, font) {
  return wasm.convertKannada(text, font);
}

/**
 * Convert mixed legacy Kannada + English / already-Unicode Kannada text.
 * @param {string} text
 * @param {import("./direct.d.ts").KannadaFont | string} [font]
 */
export function convertKannadaMixed(text, font) {
  return wasm.convertKannadaMixed(text, font);
}

/** @param {string} text */
export function looksLikeKannadaLegacy(text) {
  return wasm.looksLikeKannadaLegacy(text);
}

/** @param {string} text */
export function hasKannadaUnicode(text) {
  return wasm.hasKannadaUnicode(text);
}

/**
 * @param {string} text
 * @returns {Record<string, number>}
 */
export function scanKannadaUnmapped(text) {
  return JSON.parse(wasm.scanKannadaUnmappedJson(text));
}

/**
 * Decide whether `text` should be transcoded for the given `script` mode (`"nepali"` | `"bangla"` | `"kannada"`).
 * When `fontHint` is omitted/null, detection checks script-specific legacy markers.
 * @param {string} text
 * @param {"nepali" | "bangla" | "kannada"} [script="nepali"]
 * @param {boolean | null | undefined} [fontHint]
 * @returns {boolean}
 */
export function shouldConvert(text, script = "nepali", fontHint = null) {
  return wasm.shouldConvert(text, script, fontHint ?? undefined);
}

/**
 * Detect writable blank regions, ruled lines, empty boxes, and borderless table cells in a flat PDF.
 * Runs 100% locally in WebAssembly — the PDF never leaves the browser.
 * @param {Uint8Array} pdfBytes
 * @returns {import("./direct.d.ts").FormInspection}
 */
export function inspectFormFields(pdfBytes) {
  return JSON.parse(wasm.inspectFormFieldsJson(pdfBytes));
}

/**
 * Classify a PDF form archetype from extracted/suggested field labels.
 * @param {string[]} labels
 * @returns {import("./direct.d.ts").FormClassification | null}
 */
export function classifyFormTemplate(labels) {
  return JSON.parse(wasm.classifyFormTemplateJson(JSON.stringify(labels)));
}

/**
 * Map a profile object onto detected form fields to produce a ready-to-fill field list.
 * @param {import("./direct.d.ts").SuggestedField[]} fields
 * @param {import("./direct.d.ts").FillProfile} profile
 * @returns {import("./direct.d.ts").FillField[]}
 */
export function autofillFormFields(fields, profile) {
  return JSON.parse(
    wasm.autofillFormFieldsJson(JSON.stringify(fields), JSON.stringify(profile)),
  );
}

/**
 * Render shaped Unicode (or legacy Preeti) text onto an existing PDF without reconstructing its pages.
 * @param {Uint8Array} pdfBytes
 * @param {import("./direct.d.ts").FillRequest} request
 * @param {import("./direct.d.ts").FillFontBytes} fonts
 * @returns {Uint8Array}
 */
export function fillPdf(pdfBytes, request, fonts) {
  return wasm.fillPdf(
    pdfBytes,
    JSON.stringify(request),
    fonts.devanagariRegular,
    fonts.devanagariBold,
    fonts.latinRegular,
    fonts.latinBold,
  );
}
