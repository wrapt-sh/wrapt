/** The connect and reconnect form of an integration, derived from its catalog descriptor (plan D4). */

export type ScopeKind = 'org' | 'user';

/** The part of a catalog entry the form needs. */
export interface FormEntry {
  id: string;
  auth_mode: string;
  config_schema: Record<string, unknown>;
  secret_names: readonly string[];
  required_secrets: readonly string[];
}

export interface FormField {
  key: string;
  kind: 'config' | 'secret';
  label: string;
  required: boolean;
  /** Shown as a numeric input. */
  numeric: boolean;
  /** Sent as a number: the schema allows only integers. */
  integerOnly: boolean;
  placeholder: string;
  minimum?: number;
  maximum?: number;
  minLength?: number;
  maxLength?: number;
  pattern?: string;
}

export interface FieldError {
  key: string;
  message: string;
}

export type Values = Record<string, string>;
export type Mode = 'connect' | 'reconnect';

/** The part of a connection the form needs. */
export interface CurrentConnection {
  config?: Record<string, unknown> | null;
}

const WORDS: Record<string, string> = { api: 'API', url: 'URL' };

/** `base_url` -> `Base URL`, `folder_id` -> `Folder id`. */
export function labelFor(name: string): string {
  const words = name
    .split('_')
    .filter(Boolean)
    .map((w) => WORDS[w.toLowerCase()] ?? w.toLowerCase());
  const text = words.join(' ');
  return text.charAt(0).toUpperCase() + text.slice(1);
}

type Schema = Record<string, unknown>;

function isRecord(value: unknown): value is Schema {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** A scalar config value as text; anything else as empty. */
function text(value: unknown): string {
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return '';
}

function num(value: unknown): number | undefined {
  return typeof value === 'number' ? value : undefined;
}

function typesOf(schema: Schema): { integerOnly: boolean; numeric: boolean } {
  if (schema.type === 'integer') return { integerOnly: true, numeric: true };
  if (Array.isArray(schema.anyOf) && schema.anyOf.length > 0) {
    const types = schema.anyOf.map((m) => (isRecord(m) ? m.type : undefined));
    const allowed = types.every((t) => t === 'string' || t === 'integer');
    return { integerOnly: false, numeric: allowed && types.includes('integer') };
  }
  return { integerOnly: false, numeric: false };
}

export function isOAuth(entry: { auth_mode: string }): boolean {
  return entry.auth_mode === 'oauth2';
}

/**
 * Config fields in schema order, then one secret field per secret name.
 *
 * `required` lists what every scope needs. The schema extension keyword
 * `"x-required-for": {"<field>": ["org" | "user"]}` (ignored by JSON-schema validators) adds
 * fields required in the named scopes only, so one schema serves the organization and the personal
 * form: Acme's `product_id` is required for `org`, optional for `user`.
 */
export function fieldsFor(entry: FormEntry, scope?: ScopeKind): FormField[] {
  const properties = isRecord(entry.config_schema.properties) ? entry.config_schema.properties : {};
  const required = Array.isArray(entry.config_schema.required)
    ? (entry.config_schema.required as unknown[])
    : [];
  const scoped = isRecord(entry.config_schema['x-required-for'])
    ? entry.config_schema['x-required-for']
    : {};
  const fields: FormField[] = [];
  for (const [key, raw] of Object.entries(properties)) {
    const schema = isRecord(raw) ? raw : {};
    const field: FormField = {
      key,
      kind: 'config',
      label: labelFor(key),
      required:
        required.includes(key) ||
        (scope !== undefined &&
          Array.isArray(scoped[key]) &&
          (scoped[key] as unknown[]).includes(scope)),
      ...typesOf(schema),
      placeholder: text(schema.default),
    };
    const minimum = num(schema.minimum);
    const maximum = num(schema.maximum);
    const minLength = num(schema.minLength);
    const maxLength = num(schema.maxLength);
    if (minimum !== undefined) field.minimum = minimum;
    if (maximum !== undefined) field.maximum = maximum;
    if (minLength !== undefined) field.minLength = minLength;
    if (maxLength !== undefined) field.maxLength = maxLength;
    if (typeof schema.pattern === 'string') field.pattern = schema.pattern;
    fields.push(field);
  }
  for (const key of entry.secret_names) {
    fields.push({
      key,
      kind: 'secret',
      label: labelFor(key),
      required: entry.required_secrets.includes(key),
      numeric: false,
      integerOnly: false,
      placeholder: '',
    });
  }
  return fields;
}

/** Config values from the connection (as strings); secrets always empty. */
export function initialValues(
  fields: readonly FormField[],
  connection?: CurrentConnection,
): Values {
  const values: Values = {};
  for (const f of fields) {
    values[f.key] = f.kind === 'config' ? text(connection?.config?.[f.key]) : '';
  }
  return values;
}

function integerMessage(f: FormField): string {
  const { minimum: lo, maximum: hi } = f;
  if (lo !== undefined && hi !== undefined) {
    return `${f.label} must be a whole number between ${String(lo)} and ${String(hi)}.`;
  }
  if (lo !== undefined) return `${f.label} must be a whole number of at least ${String(lo)}.`;
  if (hi !== undefined) return `${f.label} must be a whole number of at most ${String(hi)}.`;
  return `${f.label} must be a whole number.`;
}

function checkValue(f: FormField, value: string): string | null {
  if (f.integerOnly) {
    if (!/^-?\d+$/.test(value)) return integerMessage(f);
    const n = Number(value);
    if ((f.minimum !== undefined && n < f.minimum) || (f.maximum !== undefined && n > f.maximum)) {
      return integerMessage(f);
    }
    return null;
  }
  if (f.minLength !== undefined && value.length < f.minLength) return `${f.label} is too short.`;
  if (f.maxLength !== undefined && value.length > f.maxLength) return `${f.label} is too long.`;
  if (f.pattern !== undefined) {
    try {
      if (!new RegExp(f.pattern, 'u').test(value)) return `${f.label} is not valid.`;
    } catch {
      // An unreadable pattern is left to the server.
    }
  }
  return null;
}

function configChanged(
  fields: readonly FormField[],
  values: Values,
  current: CurrentConnection | undefined,
): boolean {
  return fields.some((f) => {
    if (f.kind !== 'config') return false;
    const now = (values[f.key] ?? '').trim();
    return now !== text(current?.config?.[f.key]).trim();
  });
}

/** The first error, or null. Reconnect validates config only when it would be sent. */
export function validate(
  fields: readonly FormField[],
  values: Values,
  mode: Mode,
  current?: CurrentConnection,
): FieldError | null {
  const checkConfig = mode === 'connect' || configChanged(fields, values, current);
  for (const f of fields) {
    if (f.kind === 'config' && !checkConfig) continue;
    const value = (values[f.key] ?? '').trim();
    if (value === '') {
      if (f.required && (f.kind === 'config' || mode === 'connect')) {
        return { key: f.key, message: `${f.label} is required.` };
      }
      continue;
    }
    const message = checkValue(f, value);
    if (message) return { key: f.key, message };
  }
  return null;
}

function buildConfig(fields: readonly FormField[], values: Values): Record<string, unknown> {
  const config: Record<string, unknown> = {};
  for (const f of fields) {
    if (f.kind !== 'config') continue;
    const value = (values[f.key] ?? '').trim();
    if (value === '') continue;
    config[f.key] = f.integerOnly ? Number(value) : value;
  }
  return config;
}

function buildSecrets(fields: readonly FormField[], values: Values): Record<string, string> {
  const secrets: Record<string, string> = {};
  for (const f of fields) {
    if (f.kind !== 'secret') continue;
    const value = (values[f.key] ?? '').trim();
    if (value !== '') secrets[f.key] = value;
  }
  return secrets;
}

export interface ConnectPayload {
  provider: string;
  scope_kind: ScopeKind;
  config?: Record<string, unknown>;
  secrets?: Record<string, string>;
}

export function connectBody(
  entry: FormEntry,
  scopeKind: ScopeKind,
  fields: readonly FormField[],
  values: Values,
): ConnectPayload {
  if (isOAuth(entry)) return { provider: entry.id, scope_kind: scopeKind };
  return {
    provider: entry.id,
    scope_kind: scopeKind,
    config: buildConfig(fields, values),
    secrets: buildSecrets(fields, values),
  };
}

export interface ReconnectPayload {
  config?: Record<string, unknown>;
  secrets?: Record<string, string>;
}

export function reconnectBody(
  fields: readonly FormField[],
  values: Values,
  current: CurrentConnection,
): ReconnectPayload {
  const body: ReconnectPayload = {};
  if (configChanged(fields, values, current)) body.config = buildConfig(fields, values);
  const secrets = buildSecrets(fields, values);
  if (Object.keys(secrets).length > 0) body.secrets = secrets;
  return body;
}
