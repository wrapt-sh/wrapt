import { mcpInfo } from './events.ts';
import type { ToolFamily, ToolInfo } from './events.ts';

// OpenCode's tools as the thread shows them, the same in the chat (ACP) and in the console (HTTP).

const TOOL_FAMILIES: Readonly<Record<string, ToolFamily>> = {
  shell: 'shell', bash: 'shell', read: 'read', list: 'read', glob: 'search', grep: 'search',
  write: 'edit', edit: 'edit', patch: 'edit', multiedit: 'edit', webfetch: 'web', websearch: 'web',
  subagent: 'subagent', task: 'subagent',
};
// The ACP kind (`execute`, `edit`, ...), for a tool the list above does not name.
const KIND_FAMILIES: Readonly<Record<string, ToolFamily>> = {
  execute: 'shell', edit: 'edit', delete: 'edit', move: 'edit', read: 'read', search: 'search', fetch: 'web',
};
// A Code Mode script calling an MCP server's tool: `tools["wrapt"].wrapt_whoami(...)`.
const MCP_CALL = /tools\s*\[\s*["']([^"']+)["']\s*\]\s*\.\s*([A-Za-z0-9_.-]+)/;

export function openCodeTool(name: string, input: Record<string, unknown>, kind = ''): ToolInfo {
  if (name === 'execute' && typeof input.code === 'string') {
    const call = MCP_CALL.exec(input.code);
    if (call) return { family: 'mcp', name: call[2]!, ...mcpInfo(call[1]!, call[2]!) };
  }
  const family = Object.hasOwn(TOOL_FAMILIES, name) ? TOOL_FAMILIES[name]!
    : Object.hasOwn(KIND_FAMILIES, kind) ? KIND_FAMILIES[kind]! : 'other';
  return { family, name };
}

/** A provider's answer that means: the account reached a limit. */
export const LIMIT = /rate.?limit|\b429\b|overloaded|quota|usage limit/i;

/** "From the next message" in the thread, when the model or the effort changed. */
export function modelChangedText(model: string, effort?: string): string {
  return `From the next message: ${model}${effort ? `, effort ${effort}` : ''}`;
}
