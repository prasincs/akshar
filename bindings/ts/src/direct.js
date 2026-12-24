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
 * @param {string} text
 * @param {import("../generated/index.ts").LegacyFont | string} [font]
 */
export function transcode(text, font = "Preeti") {
  return wasm.transcode(text, font);
}

/**
 * @param {string} text
 * @param {import("../generated/index.ts").LegacyFont | string} [font]
 */
export function transcodeMixed(text, font = "Preeti") {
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
