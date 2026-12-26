import type {
  BsDateMention,
  ConfidenceReport,
  FontResolutionTier,
  LegacyFont,
} from "../generated/index.ts";

export type GrammarMode = "off" | "editorial" | "strict";

export interface DetectedFont {
  font: LegacyFont;
  tier: FontResolutionTier;
}

export interface GrammarIssue {
  span: [number, number];
  token: string;
  suggestion: string | null;
  category: string;
  severity: "error" | "ambiguous" | "variant";
  source: string;
  message: string;
}

export interface GrammarReport {
  mode: GrammarMode;
  issue_count: number;
  error_count: number;
  ambiguous_count: number;
  variant_count: number;
  clean: boolean;
  issues: GrammarIssue[];
}

export function initAkshar(
  moduleOrPath?: RequestInfo | URL | Response | BufferSource | WebAssembly.Module,
): Promise<void>;
export function version(): string;
export function detectFont(text: string, fontName?: string): DetectedFont;
export function transcode(text: string, font?: LegacyFont | "auto" | string): string;
export function transcodeMixed(text: string, font?: LegacyFont | "auto" | string): string;
export function unicodeToPreeti(text: string): string;
export function romanizedToDevanagari(text: string): string;
export function lintUnicodeConfidence(text: string): ConfidenceReport;
export function checkNepaliGrammar(text: string, mode?: GrammarMode): GrammarReport;
export function extractBsDates(text: string): BsDateMention[];
export function convertBijoy(text: string): string;
export function convertBijoyMixed(text: string): string;
export function looksLikeBijoy(text: string): boolean;
export function hasBengaliUnicode(text: string): boolean;
export function scanBijoyUnmapped(text: string): Record<string, number>;
export type ScriptMode = "nepali" | "bangla";
export function shouldConvert(text: string, script?: ScriptMode, fontHint?: boolean | null): boolean;
