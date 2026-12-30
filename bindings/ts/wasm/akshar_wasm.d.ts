/* tslint:disable */
/* eslint-disable */

export function autofillFormFieldsJson(fields_json: string, profile_json: string): string;

export function capabilitiesJson(): string;

export function checkNepaliGrammarJson(text: string, mode?: string | null): string;

export function classifyFormTemplateJson(labels_json: string): string;

export function convertBijoy(text: string): string;

export function convertBijoyMixed(text: string): string;

export function convertKannada(text: string, font?: string | null): string;

export function convertKannadaMixed(text: string, font?: string | null): string;

export function detectFontJson(text: string, font_name?: string | null): string;

export function extractBsDatesJson(text: string): string;

export function fillPdf(pdf_bytes: Uint8Array | number[], request_json: string, devanagari_regular: Uint8Array | number[], devanagari_bold: Uint8Array | number[], latin_regular: Uint8Array | number[], latin_bold: Uint8Array | number[]): Uint8Array;

export function hasBengaliUnicode(text: string): boolean;

export function hasKannadaUnicode(text: string): boolean;

export function inspectFormFieldsJson(pdf_bytes: Uint8Array | number[]): string;

export function lintUnicodeConfidenceJson(text: string): string;

export function looksLikeBijoy(text: string): boolean;

export function looksLikeKannadaLegacy(text: string): boolean;

export function romanizedToDevanagari(text: string): string;

export function scanBijoyUnmappedJson(text: string): string;

export function scanKannadaUnmappedJson(text: string): string;

export function shouldConvert(text: string, script?: string | null, font_hint?: boolean | null): boolean;

export function transcode(text: string, font?: string | null): string;

export function transcodeMixed(text: string, font?: string | null): string;

export function unicodeToPreeti(text: string): string;

export function version(): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly autofillFormFieldsJson: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly capabilitiesJson: () => [number, number, number, number];
    readonly checkNepaliGrammarJson: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly classifyFormTemplateJson: (a: number, b: number) => [number, number, number, number];
    readonly convertBijoy: (a: number, b: number) => [number, number];
    readonly convertBijoyMixed: (a: number, b: number) => [number, number];
    readonly convertKannada: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly convertKannadaMixed: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly detectFontJson: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly extractBsDatesJson: (a: number, b: number) => [number, number, number, number];
    readonly fillPdf: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number, j: number, k: number, l: number) => [number, number, number, number];
    readonly hasBengaliUnicode: (a: number, b: number) => number;
    readonly hasKannadaUnicode: (a: number, b: number) => number;
    readonly inspectFormFieldsJson: (a: number, b: number) => [number, number, number, number];
    readonly lintUnicodeConfidenceJson: (a: number, b: number) => [number, number, number, number];
    readonly looksLikeBijoy: (a: number, b: number) => number;
    readonly looksLikeKannadaLegacy: (a: number, b: number) => number;
    readonly romanizedToDevanagari: (a: number, b: number) => [number, number];
    readonly scanBijoyUnmappedJson: (a: number, b: number) => [number, number, number, number];
    readonly scanKannadaUnmappedJson: (a: number, b: number) => [number, number, number, number];
    readonly shouldConvert: (a: number, b: number, c: number, d: number, e: number) => [number, number, number];
    readonly transcode: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly transcodeMixed: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly unicodeToPreeti: (a: number, b: number) => [number, number];
    readonly version: () => [number, number];
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
