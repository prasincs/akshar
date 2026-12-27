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
export interface SdkCapabilities {
  version: string;
  capabilities: string[];
}
export function capabilities(): SdkCapabilities;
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
export type KannadaFont = "nudi" | "baraha" | "kuvempu" | "unicode";
export function convertKannada(text: string, font?: KannadaFont | string): string;
export function convertKannadaMixed(text: string, font?: KannadaFont | string): string;
export function looksLikeKannadaLegacy(text: string): boolean;
export function hasKannadaUnicode(text: string): boolean;
export function scanKannadaUnmapped(text: string): Record<string, number>;
export type ScriptMode = "nepali" | "bangla" | "kannada";
export function shouldConvert(text: string, script?: ScriptMode, fontHint?: boolean | null): boolean;

export interface PdfFormPage {
  page_number: number;
  width_pt: number;
  height_pt: number;
}

export interface FillRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type FieldSource = "printed_blank" | "ruled_line" | "empty_rectangle" | "table_cell";

export interface SuggestedField {
  id: string;
  page_number: number;
  rect: FillRect;
  label: string;
  confidence: number;
  source: FieldSource;
  multiline: boolean;
}

export interface FormInspection {
  pages: PdfFormPage[];
  fields: SuggestedField[];
  warnings: string[];
}

export type FormTemplateKind =
  | "leave_application"
  | "bank_kyc"
  | "tax_registration"
  | "invoice"
  | "general_table";

export interface FormClassification {
  kind: FormTemplateKind;
  confidence: number;
  matched_keywords: number;
}

export interface FillProfile {
  full_name: string;
  designation: string;
  department: string;
  address: string;
  phone: string;
  email: string;
  date: string;
  date_to: string;
  leave_type: string;
  reason: string;
  account_no: string;
  branch: string;
  citizenship_no: string;
  occupation: string;
  pan_no: string;
  fiscal_year: string;
  invoice_no: string;
  item_description: string;
  qty: string;
  amount: string;
  total: string;
  notes: string;
}

export type FillExportEncoding = "unicode" | "preeti_legacy";
export type FillTextAlign = "left" | "center" | "right";
export type FillImageFit = "contain" | "stretch";

export interface FillField {
  id: string;
  page_number: number;
  rect: FillRect;
  text: string;
  font_size_pt?: number;
  color?: string;
  align?: FillTextAlign;
}

export interface FillImage {
  id: string;
  page_number: number;
  rect: FillRect;
  /** Raw base64 or data:image/{png,jpeg};base64,... */
  data: string;
  fit?: FillImageFit;
}

export interface FillRequest {
  fields: FillField[];
  images?: FillImage[];
  encoding?: FillExportEncoding;
}

export interface FillFontBytes {
  devanagariRegular: Uint8Array;
  devanagariBold: Uint8Array;
  latinRegular: Uint8Array;
  latinBold: Uint8Array;
}

export function inspectFormFields(pdfBytes: Uint8Array): FormInspection;
export function classifyFormTemplate(labels: string[]): FormClassification | null;
export function autofillFormFields(fields: SuggestedField[], profile: FillProfile): FillField[];
export function fillPdf(
  pdfBytes: Uint8Array,
  request: FillRequest,
  fonts: FillFontBytes,
): Uint8Array;
