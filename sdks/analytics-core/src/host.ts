/** The module host: what `autocapture`, `forms` and DT9's `flags` plug into (D8). */

import type { CollectionMode, WireConsent } from './consent.ts';
import type { JsonObject } from './wire.ts';

export interface HostIds {
  anonymousId?: string;
  userId?: string;
  groupId?: string;
  groups: Record<string, string>;
}

export interface ModuleHost {
  ids(): HostIds;
  consent(): WireConsent;
  mode(): CollectionMode;
  mayUseDevice(): boolean;
  track(event: string, props?: JsonObject): void;
  /** Subscribe to identity or consent changes; returns the unsubscribe function. */
  onChange(cb: () => void): () => void;
}

export interface HxModule {
  name: string;
  setup(host: ModuleHost): void;
}
