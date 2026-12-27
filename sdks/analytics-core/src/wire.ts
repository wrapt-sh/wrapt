/** Segment Spec message types with the Wrapt `context` extensions (protocol v1, D2). */

import type { WireConsent } from './consent.ts';

export type MessageType = 'track' | 'page' | 'identify' | 'group' | 'alias';
export type Source = 'web' | 'app' | 'server' | 'cli';

export type Json = string | number | boolean | null | Json[] | { [key: string]: Json | undefined };
export type JsonObject = { [key: string]: Json | undefined };

export interface Library {
  name: string;
  version: string;
}

export interface WraptContext {
  namespace?: string;
  release?: string;
  environment?: string;
  source: Source;
  debug?: true;
  webdriver?: true;
  /** Consent evidence record (D7a). */
  evidence?: true;
}

export interface ClickIds {
  gclid?: string;
  gbraid?: string;
  wbraid?: string;
  msclkid?: string;
  fbclid?: string;
  li_fat_id?: string;
  ttclid?: string;
  twclid?: string;
  rdt_cid?: string;
}

export interface Campaign {
  source?: string;
  medium?: string;
  name?: string;
  term?: string;
  content?: string;
  ref?: string;
  click_ids?: ClickIds;
}

export interface PageContext {
  path?: string;
  referrer?: string;
  search?: string;
  title?: string;
  url?: string;
}

export interface Context {
  library?: Library;
  harness?: WraptContext;
  groupId?: string;
  groups?: Record<string, string>;
  consent?: WireConsent | Partial<WireConsent>;
  page?: PageContext;
  screen?: { width: number; height: number };
  locale?: string;
  campaign?: Campaign;
  [key: string]: Json | undefined | object;
}

export interface Message {
  type: MessageType;
  messageId: string;
  timestamp: string;
  anonymousId?: string;
  userId?: string;
  event?: string;
  name?: string;
  properties?: JsonObject;
  traits?: JsonObject;
  groupId?: string;
  previousId?: string;
  context: Context;
}

/** Server request body: `POST {host}/v1/batch`. */
export interface ServerBatchBody {
  batch: Message[];
  sentAt: string;
}

/** Browser request body: `POST {apiHost}/e`, `Content-Type: text/plain`. */
export interface BrowserBatchBody {
  writeKey: string;
  sentAt: string;
  batch: Message[];
}
