import type { ThreadDeltaEventV1 } from '../types';

/*
 * The delta reducer (AG6b D2.5, D5). The delta channel is ephemeral and the server coalesces what
 * a slow reader has not read yet. Deltas are INCREMENTAL on the wire (AG6a `MessageAgentDeltaData`
 * and `ToolOutputDeltaData` in events/v1.rs): `text` and `chunk` are only what was added, and the
 * server concatenates consecutive deltas of the same `msg_id` or `call_id`.
 */

/** The partial text per `msg_id` and per `call_id`. */
export interface Deltas {
  /** `msg_id` to the agent text received so far. */
  readonly messages: ReadonlyMap<string, string>;
  /** `call_id` to the tool output received so far. */
  readonly tools: ReadonlyMap<string, string>;
  /**
   * `msg_id` to the subagent that streams it (its `parent`, TC7); the main agent's have none.
   * A tool's output needs none: its card belongs to one timeline already.
   */
  readonly parents: ReadonlyMap<string, string>;
}

export const EMPTY_DELTAS: Deltas = { messages: new Map(), tools: new Map(), parents: new Map() };

interface DeltaChunk {
  offset: number;
  data: unknown;
}

function asDelta(data: unknown): ThreadDeltaEventV1 | undefined {
  if (typeof data !== 'object' || data === null) return undefined;
  const d = data as { kind?: unknown; data?: unknown };
  if (d.kind !== 'message.agent.delta' && d.kind !== 'tool.output.delta') return undefined;
  if (typeof d.data !== 'object' || d.data === null) return undefined;
  return data as ThreadDeltaEventV1;
}

/**
 * Folds delta chunks into the partial texts. Chunks are applied in offset order whatever the
 * arrival order, and a repeated offset counts once. A late subscriber sees only the chunks that
 * arrived (the tail), and the final
 * `message.agent` or `tool.completed` replaces the partial in the timeline.
 */
export function reduceDeltas(chunks: readonly DeltaChunk[]): Deltas {
  const seen = new Set<number>();
  const ordered = [...chunks].sort((a, b) => a.offset - b.offset);
  const messages = new Map<string, string>();
  const tools = new Map<string, string>();
  const parents = new Map<string, string>();
  const fold = (into: Map<string, string>, id: string, piece: string): void => {
    into.set(id, (into.get(id) ?? '') + piece);
  };
  for (const chunk of ordered) {
    if (seen.has(chunk.offset)) continue;
    seen.add(chunk.offset);
    const delta = asDelta(chunk.data);
    if (!delta) continue;
    if (delta.kind === 'message.agent.delta') {
      fold(messages, delta.data.msg_id, delta.data.text);
      if (delta.parent !== undefined) parents.set(delta.data.msg_id, delta.parent);
    } else fold(tools, delta.data.call_id, delta.data.chunk);
  }
  return { messages, tools, parents };
}
