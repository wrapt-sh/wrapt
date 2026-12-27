/** UTM, `ref` and click ids from the landing URL (WEB-FR-07). */

import type { Campaign, ClickIds } from '@wrapt/analytics-core';

const CLICK_ID_KEYS = [
  'gclid',
  'gbraid',
  'wbraid',
  'msclkid',
  'fbclid',
  'li_fat_id',
  'ttclid',
  'twclid',
  'rdt_cid',
] as const;

export function parseCampaign(search: string): Campaign | undefined {
  let p: URLSearchParams;
  try {
    p = new URLSearchParams(search);
  } catch {
    return undefined;
  }
  const c: Campaign = {};
  const map: [keyof Campaign, string][] = [
    ['source', 'utm_source'],
    ['medium', 'utm_medium'],
    ['name', 'utm_campaign'],
    ['term', 'utm_term'],
    ['content', 'utm_content'],
    ['ref', 'ref'],
  ];
  for (const [field, param] of map) {
    const v = p.get(param);
    if (v) (c as Record<string, string>)[field] = v;
  }
  const ids: ClickIds = {};
  for (const k of CLICK_ID_KEYS) {
    const v = p.get(k);
    if (v) ids[k] = v;
  }
  if (Object.keys(ids).length > 0) c.click_ids = ids;
  return Object.keys(c).length > 0 ? c : undefined;
}
