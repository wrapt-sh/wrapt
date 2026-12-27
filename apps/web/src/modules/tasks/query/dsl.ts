import type { Condition, Filter, QueryOp, QueryValue } from '../types';
import { field, FIELDS, type QueryField } from './fields';

export interface QueryExpression {
  filter: Filter | null;
  text: string | null;
}
export interface ParseError {
  error: string;
  position: number;
}
export type ParseResult = QueryExpression | ParseError;
export const isRelative = (value: string): boolean =>
  /^(today|yesterday|tomorrow|start_of_week|end_of_week|start_of_month|[+-][0-9]{1,5}[dwmy])$/.test(
    value,
  );

class DslError extends Error {
  constructor(
    message: string,
    readonly position: number,
  ) {
    super(message);
  }
}
const whitespace = (c: string | undefined): boolean =>
  c !== undefined && /\p{White_Space}/u.test(c);
const condition = (field: string, op: QueryOp, value: QueryValue): Condition => ({
  field,
  op,
  value,
});

class Scanner {
  private readonly chars: string[];
  private pos = 0;
  // Rust's error positions count Unicode scalar values.
  constructor(source: string) {
    this.chars = Array.from(source);
  }
  private peek() {
    return this.chars[this.pos];
  }
  private fail(message: string, position = this.pos): never {
    throw new DslError(message, position);
  }
  private quoted(): string {
    const start = this.pos++;
    let value = '';
    while (this.pos < this.chars.length) {
      const c = this.chars[this.pos++] ?? '';
      if (c === '"') return value;
      if (c === '\\') {
        const next = this.chars[this.pos];
        if (next !== '"' && next !== '\\')
          this.fail('invalid escape (only \\" and \\\\ are allowed)', this.pos - 1);
        value += next;
        this.pos++;
      } else value += c;
    }
    return this.fail('unterminated quote', start);
  }
  private value(): string {
    const start = this.pos;
    if (this.peek() === '"') {
      const value = this.quoted();
      if (this.peek() !== undefined && this.peek() !== ',' && !whitespace(this.peek()))
        this.fail(`unexpected ${this.peek() ?? ''} after the closing quote`);
      return value;
    }
    while (this.peek() !== undefined && this.peek() !== ',' && !whitespace(this.peek())) this.pos++;
    if (this.pos === start) this.fail('empty value');
    return this.chars.slice(start, this.pos).join('');
  }
  private scalar(f: QueryField, value: string, start: number): QueryValue {
    if (f.type === 'number') {
      const n = Number(value);
      if (!/^[+-]?[0-9]+$/.test(value) || !Number.isSafeInteger(n))
        this.fail(`field ${f.name} expects a safe integer`, start);
      return n;
    }
    if (f.type === 'decimal') {
      const n = Number(value);
      if (!/^-?(0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?$/.test(value) || !Number.isFinite(n))
        this.fail(`field ${f.name} expects a finite JSON number, got ${value}`, start);
      return n;
    }
    return isRelative(value) ? { relative: value } : value;
  }
  private term(
    name: string,
    negated: boolean,
    separator: string,
    values: string[],
    start: number,
  ): Filter {
    const f = field(name);
    if (name === 'linked') this.fail('linked conditions need the JSON form', start);
    if (!f)
      this.fail(
        `unknown field ${name}; valid fields: ${FIELDS.map((f) => f.name).join(', ')}`,
        start,
      );
    const first = values[0] ?? '';
    const single = values.length === 1;
    if (separator !== ':') {
      if (!['number', 'decimal', 'date', 'instant'].includes(f.type))
        this.fail(`field ${name} does not support comparisons`, start);
      if (negated)
        this.fail(`a comparison on ${name} cannot be negated; use the opposite comparison`, start);
      const op = { '<': 'lt', '<=': 'lte', '>': 'gt', '>=': 'gte' }[separator] as QueryOp;
      return condition(name, op, this.scalar(f, first, start));
    }
    if (f.type === 'bool') {
      if (!single) this.fail(`field ${name} expects one boolean value`, start);
      if (first !== 'true' && first !== 'false')
        this.fail(`field ${name} expects true or false`, start);
      return condition(name, negated ? 'neq' : 'eq', first === 'true');
    }
    if (['enum', 'user', 'ref'].includes(f.type)) {
      return condition(
        name,
        single ? (negated ? 'neq' : 'eq') : negated ? 'not_in' : 'in',
        single ? first : values,
      );
    }
    if (f.type === 'text_array')
      return condition(name, negated ? 'contains_none' : 'contains_any', values);
    if (negated)
      this.fail(
        `field ${name} cannot be negated: it has no negative operator; use the JSON form`,
        start,
      );
    const terms = values.map((value) =>
      condition(
        name,
        f.type === 'text' ? 'contains' : 'eq',
        f.type === 'text' ? value : this.scalar(f, value, start),
      ),
    );
    return single ? (terms[0] as Condition) : { or: terms };
  }
  run(): QueryExpression {
    const terms: Filter[] = [];
    const words: string[] = [];
    while (this.pos < this.chars.length) {
      while (whitespace(this.peek())) this.pos++;
      if (this.peek() === undefined) break;
      const start = this.pos;
      if (this.peek() === '"') {
        words.push(this.quoted());
        if (this.peek() !== undefined && !whitespace(this.peek()))
          this.fail(`unexpected ${this.peek() ?? ''} after the closing quote`);
        continue;
      }
      const header = /^(-?)([a-z][a-z0-9_.]*)(:|<=|>=|<|>)/.exec(
        this.chars.slice(this.pos).join(''),
      );
      if (header) {
        const name = header[2] ?? '';
        const sep = header[3] ?? ':';
        this.pos += header[0].length;
        const values: string[] = [];
        try {
          values.push(this.value());
          while (this.peek() === ',') {
            if (sep !== ':') this.fail('a comparison takes one value');
            this.pos++;
            values.push(this.value());
          }
        } catch (error) {
          if (error instanceof DslError && field(name)?.type === 'decimal')
            this.fail(`field ${name}: ${error.message}`, error.position);
          throw error;
        }
        terms.push(this.term(name, header[1] === '-', sep, values, start));
      } else {
        while (this.peek() !== undefined && !whitespace(this.peek())) this.pos++;
        words.push(this.chars.slice(start, this.pos).join(''));
      }
    }
    return {
      filter: terms.length > 1 ? { and: terms } : (terms[0] ?? null),
      text: words.length > 0 ? words.join(' ') : null,
    };
  }
}

export function parse(source: string): ParseResult {
  try {
    return new Scanner(source).run();
  } catch (error) {
    if (error instanceof DslError) return { error: error.message, position: error.position };
    throw error;
  }
}

const quote = (value: string): string => `"${value.replace(/["\\]/g, '\\$&')}"`;
const token = (value: string): string =>
  value !== '' && !value.startsWith('=') && !/[\s"\\,]/u.test(value) ? value : quote(value);
function valueToken(value: QueryValue | undefined): string | null {
  if (typeof value === 'string') return token(value);
  if (typeof value === 'number')
    return Number.isFinite(value) ? (Object.is(value, -0) ? '-0' : String(value)) : null;
  if (typeof value === 'boolean') return String(value);
  if (
    value &&
    !Array.isArray(value) &&
    typeof value === 'object' &&
    'relative' in value &&
    isRelative(value.relative)
  )
    return value.relative;
  return null;
}
function printCondition(c: Condition): string | null {
  if (!field(c.field) || c.field === 'linked') return null;
  const v = valueToken(c.value);
  if (v !== null) {
    const signs: Partial<Record<QueryOp, string>> = {
      eq: ':',
      contains: ':',
      neq: ':',
      lt: '<',
      lte: '<=',
      gt: '>',
      gte: '>=',
    };
    const sign = signs[c.op];
    if (sign) return `${c.op === 'neq' ? '-' : ''}${c.field}${sign}${v}`;
  }
  if (Array.isArray(c.value) && ['in', 'not_in', 'contains_any', 'contains_none'].includes(c.op)) {
    if (
      c.value.length < (c.op === 'contains_any' || c.op === 'contains_none' ? 1 : 2) ||
      c.value.some((v) => typeof v !== 'string')
    )
      return null;
    return `${c.op === 'not_in' || c.op === 'contains_none' ? '-' : ''}${c.field}:${c.value.map((v) => token(String(v))).join(',')}`;
  }
  return null;
}
function printFilter(filter: Filter): string | null {
  if ('field' in filter) return printCondition(filter);
  if ('and' in filter) {
    if (filter.and.length < 2 || filter.and.some((f) => 'and' in f)) return null;
    const parts = filter.and.map(printFilter);
    return parts.every((p) => p !== null) ? parts.join(' ') : null;
  }
  const first = filter.or[0];
  if (filter.or.length < 2 || !first || !('field' in first)) return null;
  const values: string[] = [];
  for (const c of filter.or) {
    if (
      !('field' in c) ||
      c.field !== first.field ||
      c.op !== first.op ||
      !['eq', 'contains'].includes(c.op) ||
      typeof c.value === 'boolean'
    )
      return null;
    const value = valueToken(c.value);
    if (value === null) return null;
    values.push(value);
  }
  return `${first.field}:${values.join(',')}`;
}

/** Structural equality also ignores JSON object member order. */
export function sameFilter(a: Filter | null, b: Filter | null): boolean {
  if (a === null || b === null) return a === b;
  if ('and' in a)
    return (
      'and' in b &&
      a.and.length === b.and.length &&
      a.and.every((f, i) => sameFilter(f, b.and[i] ?? null))
    );
  if ('or' in a)
    return (
      'or' in b &&
      a.or.length === b.or.length &&
      a.or.every((f, i) => sameFilter(f, b.or[i] ?? null))
    );
  return (
    'field' in b &&
    a.field === b.field &&
    a.op === b.op &&
    JSON.stringify(a.value) === JSON.stringify(b.value)
  );
}

/** Null means the DSL would lose structure or change an operator's meaning. */
export function print(query: QueryExpression): string | null {
  const filter = query.filter === null ? '' : printFilter(query.filter);
  if (filter === null) return null;
  const out = [filter, query.text === null ? '' : quote(query.text)]
    .filter((s) => s !== '')
    .join(' ');
  const parsed = parse(out);
  return !('error' in parsed) &&
    sameFilter(parsed.filter, query.filter) &&
    parsed.text === query.text
    ? out
    : null;
}
