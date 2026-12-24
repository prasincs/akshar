export interface WebMcpToolDescriptor {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
}

export interface AksharWebMcpBridge {
  readonly version: string;
  readonly navigatorModelContext: boolean;
  listTools(): WebMcpToolDescriptor[];
  callTool<TResult = unknown>(
    name: string,
    args?: Record<string, unknown> | string,
  ): Promise<TResult>;
}

declare global {
  interface Window {
    __aksharWebMcp?: AksharWebMcpBridge;
  }
}

export function getAksharWebMcp(
  win?: Window & { __aksharWebMcp?: AksharWebMcpBridge },
): AksharWebMcpBridge | null;

export function listAksharWebMcpTools(
  win?: Window & { __aksharWebMcp?: AksharWebMcpBridge },
): WebMcpToolDescriptor[];

export function callAksharWebMcpTool<TResult = unknown>(
  name: string,
  args?: Record<string, unknown> | string,
  win?: Window & { __aksharWebMcp?: AksharWebMcpBridge },
): Promise<TResult>;
