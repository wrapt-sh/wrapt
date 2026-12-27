import type { ModuleId } from '@/shell/sdk/manifest';

/** The ten modules a token scope can name (`<module>:read|write`, ADR-0009), in menu order. */
export const SCOPE_MODULES: readonly { id: ModuleId; label: string }[] = [
  { id: 'tasks', label: 'Tasks' },
  { id: 'notes', label: 'Notes' },
  { id: 'meetings', label: 'Meetings' },
  { id: 'threads', label: 'Threads' },
  { id: 'loops', label: 'Loops' },
  { id: 'web', label: 'Web Analytics' },
  { id: 'product', label: 'Product Analytics' },
  { id: 'revenue', label: 'Revenue Analytics' },
  { id: 'ab', label: 'A/B Tests' },
  { id: 'crm', label: 'CRM' },
  { id: 'campaigns', label: 'Campaigns' },
];

export const SCOPE_LEVELS = ['read', 'write'] as const;
export type ScopeLevel = (typeof SCOPE_LEVELS)[number];

export const scopeName = (module: ModuleId, level: ScopeLevel): string => `${module}:${level}`;

const ALL_SCOPES: readonly string[] = SCOPE_MODULES.flatMap((m) =>
  SCOPE_LEVELS.map((level) => scopeName(m.id, level)),
);

/** What a token list shows: "All modules" when every module is read and write, otherwise the scopes. */
export function describeScopes(scopes: readonly string[]): string[] {
  const set = new Set(scopes);
  const extra = scopes.filter((s) => !ALL_SCOPES.includes(s));
  if (ALL_SCOPES.every((s) => set.has(s))) return ['All modules', ...extra];
  return [...scopes];
}

export const TOKEN_NAME_MAX = 100;
export const TOKEN_DAYS_DEFAULT = 90;
export const TOKEN_DAYS_MAX = 365;

export interface TokenFormErrors {
  name?: string;
  scopes?: string;
  days?: string;
}

/** ADR-0009: name 1 to 100 characters, expiry 1 to 365 whole days, at least one scope when limited. */
export function validateTokenForm(input: {
  name: string;
  limited: boolean;
  scopes: ReadonlySet<string>;
  days: string;
}): TokenFormErrors {
  const errors: TokenFormErrors = {};
  const name = input.name.trim();
  if (name.length < 1 || name.length > TOKEN_NAME_MAX) {
    errors.name = `Use 1 to ${String(TOKEN_NAME_MAX)} characters.`;
  }
  if (input.limited && input.scopes.size === 0) errors.scopes = 'Choose at least one scope.';
  const days = Number(input.days);
  if (input.days.trim() === '' || !Number.isInteger(days) || days < 1 || days > TOKEN_DAYS_MAX) {
    errors.days = `Use a whole number from 1 to ${String(TOKEN_DAYS_MAX)} days.`;
  }
  return errors;
}
