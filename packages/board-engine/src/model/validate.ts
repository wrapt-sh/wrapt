import { isValidItemId } from './ids.ts';
import { validateItemData } from './item-data.ts';
import { isItemType, isRecord } from './types.ts';

export interface ValidationResult {
  ok: boolean;
  errors: string[];
}

function isNum(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/**
 * Checks the shape of an item snapshot (id grammar, known type, geometry, rank, style and data
 * objects, and the V1 per-kind data conventions with the 16,000 character cap on `s` plus `d`).
 * Unknown keys are allowed.
 */
export function validateItem(raw: unknown): ValidationResult {
  const errors: string[] = [];
  if (!isRecord(raw)) return { ok: false, errors: ['item must be an object'] };
  if (!isValidItemId(raw['id'])) errors.push('id must be 12 characters from [A-Za-z0-9_-]');
  if (!isItemType(raw['t'])) errors.push('t must be a known item type');
  const g = raw['g'];
  if (!Array.isArray(g) || g.length !== 6) {
    errors.push('g must be an array [x, y, w, h, r, p]');
  } else {
    const parts = g as unknown[];
    const labels = ['x', 'y', 'w', 'h', 'r'];
    labels.forEach((label, index) => {
      if (!isNum(parts[index])) errors.push(`g.${label} must be a finite number`);
    });
    const w = parts[2];
    const h = parts[3];
    if (isNum(w) && w < 0) errors.push('g.w must be >= 0');
    if (isNum(h) && h < 0) errors.push('g.h must be >= 0');
    const p = parts[5];
    if (p !== null && typeof p !== 'string') errors.push('g.p must be a string or null');
  }
  const z = raw['z'];
  if (typeof z !== 'string' || z === '') errors.push('z must be a non-empty string');
  for (const key of ['s', 'd', 'c']) {
    const value = raw[key];
    if (value !== undefined && value !== null && !isRecord(value)) {
      errors.push(`${key} must be an object`);
    }
  }
  if (raw['lock'] !== undefined && typeof raw['lock'] !== 'boolean') {
    errors.push('lock must be a boolean');
  }
  const type = raw['t'];
  if (isItemType(type)) {
    const style = raw['s'];
    const data = raw['d'];
    const s = isRecord(style) ? style : undefined;
    const d = isRecord(data) ? data : undefined;
    errors.push(...validateItemData(type, s, d));
  }
  const pr = raw['pr'];
  if (pr !== undefined && pr !== null && typeof pr !== 'string') {
    errors.push('pr must be a string or null');
  }
  return { ok: errors.length === 0, errors };
}
