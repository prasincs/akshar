/**
 * Zero-dependency ESM helper wrapping akshar's browser WebMCP bridge
 * (`window.__aksharWebMcp` and native `navigator.modelContext`).
 */

/**
 * Retrieve the installed `window.__aksharWebMcp` bridge, or `null` if akshar
 * has not mounted yet (or in non-browser runtimes).
 * @param {Window & { __aksharWebMcp?: import("./webmcp.d.ts").AksharWebMcpBridge }} [win]
 */
export function getAksharWebMcp(win = typeof window !== "undefined" ? window : undefined) {
  if (!win || !win.__aksharWebMcp) {
    return null;
  }
  return win.__aksharWebMcp;
}

/**
 * List registered WebMCP tools exposed by the active akshar page.
 */
export function listAksharWebMcpTools(win) {
  const bridge = getAksharWebMcp(win);
  return bridge ? bridge.listTools() : [];
}

/**
 * Invoke a registered WebMCP tool by name with JSON arguments.
 * @param {string} name
 * @param {Record<string, unknown> | string} [args]
 */
export async function callAksharWebMcpTool(name, args = {}, win) {
  const bridge = getAksharWebMcp(win);
  if (!bridge) {
    throw new Error("window.__aksharWebMcp bridge is not installed yet");
  }
  return bridge.callTool(name, args);
}
