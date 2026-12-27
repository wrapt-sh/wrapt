import type { TaskType } from '../types';

const seeds: Record<string, readonly [string, string]> = {
  dev: ['#5e6ad2', 'var(--s1)'], // color-check-ignore: server seed colour identifies an unedited built-in
  mkt: ['#d59748', 'var(--s2)'], // color-check-ignore: server seed colour identifies an unedited built-in
  sales: ['#45a887', 'var(--s3)'], // color-check-ignore: server seed colour identifies an unedited built-in
  ab: ['#a86bc2', 'var(--s4)'], // color-check-ignore: server seed colour identifies an unedited built-in
  infra: ['#5a94c5', 'var(--s5)'], // color-check-ignore: server seed colour identifies an unedited built-in
  harness: ['#c66a80', 'var(--s6)'], // color-check-ignore: server seed colour identifies an unedited built-in
};

/** Map untouched built-ins to theme tokens while honouring stored administrator colours. */
export function typeColor({ key, color }: Pick<TaskType, 'key' | 'color'>): string {
  const seed = Object.hasOwn(seeds, key) ? seeds[key] : undefined;
  if (seed && color.toLowerCase() === seed[0]) return seed[1];
  return /^(?:#[0-9a-fA-F]{3}(?:[0-9a-fA-F]{3})?|var\(--s[1-6]\))$/.test(color)
    ? color
    : 'var(--fg-3)';
}
