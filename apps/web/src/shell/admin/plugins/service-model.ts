import type { PillVariant } from '@wrapt/ui';

/** What the plugin's tool refresh and health checks reported, as lines for the warning notes. */
const REASONS: Record<string, (tool: string) => string> = {
  not_approved: (tool) => `Tool ${tool} ignored: not approved.`,
  invalid_schema: (tool) => `Tool ${tool} ignored: its input schema is invalid.`,
  duplicate: (tool) => `Tool ${tool} ignored: listed twice.`,
  name_too_long: (tool) => `Tool ${tool} ignored: its name is too long.`,
  too_many_tools: (tool) => `Tool ${tool} ignored: the service offers too many tools.`,
  not_served: (tool) => `Approved tool ${tool} was not returned by the service.`,
};

/**
 * The warnings of a service plugin (`warnings` is any JSON): the server sends `{ tool, reason }`
 * objects; a plain string is kept as it is and anything else is dropped.
 */
export function warningLines(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const lines: string[] = [];
  for (const item of value as unknown[]) {
    if (typeof item === 'string') {
      lines.push(item);
      continue;
    }
    if (typeof item !== 'object' || item === null) continue;
    const { tool, reason } = item as { tool?: unknown; reason?: unknown };
    if (typeof reason !== 'string') continue;
    const name = typeof tool === 'string' ? tool : '';
    if (reason === 'unnamed_tool') {
      lines.push('A tool without a name was ignored.');
      continue;
    }
    lines.push(REASONS[reason]?.(name) ?? `Tool ${name}: ${reason}.`);
  }
  return lines;
}

/** The health pill: variant and label. `last_error` is a short text, never a response body. */
export function healthPill(
  status: string,
  lastError: string | null | undefined,
): { variant: PillVariant; label: string } {
  if (status === 'healthy') return { variant: 'run', label: 'Healthy' };
  if (status === 'unhealthy') {
    return {
      variant: 'rec',
      label: lastError ? `Unhealthy: ${lastError}` : 'Unhealthy: unreachable',
    };
  }
  return { variant: 'done', label: 'Not checked yet' };
}

const DELIVERY: Record<string, { variant: PillVariant; label: string }> = {
  delivered: { variant: 'ship', label: 'Delivered' },
  retrying: { variant: 'idle', label: 'Retrying' },
  pending: { variant: 'idle', label: 'Pending' },
  dead: { variant: 'rec', label: 'Dead' },
  cancelled: { variant: 'done', label: 'Cancelled' },
  cancelled_unauthorized: { variant: 'done', label: 'Cancelled: unauthorized' },
};

/** The status pill of a delivery; an unknown status shows as it is. */
export function deliveryPill(status: string): { variant: PillVariant; label: string } {
  return DELIVERY[status] ?? { variant: 'done', label: status };
}

/** The filters of the deliveries list; `all` sends no status. */
export const DELIVERY_FILTERS = [
  { value: 'all', label: 'All' },
  { value: 'delivered', label: 'Delivered' },
  { value: 'retrying', label: 'Retrying' },
  { value: 'dead', label: 'Dead' },
] as const;
export type DeliveryFilter = (typeof DELIVERY_FILTERS)[number]['value'];

/** `scoring.acme.example` for `https://scoring.acme.example/x`; the text itself when unreadable. */
export function endpointHost(endpoint: string): string {
  try {
    return new URL(endpoint).host;
  } catch {
    return endpoint;
  }
}

/** A tool's doc name is `<plugin id>.<tool>`; the section shows the tool part. */
export function toolLabel(plugin: string, docName: string): string {
  return docName.startsWith(`${plugin}.`) ? docName.slice(plugin.length + 1) : docName;
}
