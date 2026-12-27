/** ADR-0011 search response, as the palette and `/search` consume it. */

import type { HighlightRange, SearchItem } from '../sdk/manifest';

export type { HighlightRange, SearchItem };

/** A hit with the project it lives in (`SearchHit.project_id`, PJ1b; absent until the server sends it). */
export type ProjectSearchItem = SearchItem & { project_id?: string };

export interface SearchGroup {
  kind: string;
  total_estimate: number;
  items: ProjectSearchItem[];
}

export interface SearchResponse {
  groups: SearchGroup[];
}

export interface SearchOptions {
  /** Items per group (ADR-0011 `group=kind&limit=`); default 5. */
  limit?: number;
  kinds?: readonly string[];
  signal?: AbortSignal;
  /**
   * The project scope (ADR-0112, PJ1b): a slug, or `all` for every project the person can see.
   * Absent while projects are not enabled; the server then searches the one project.
   */
  project?: string;
  /** Overrides the provider's delay for this call, in ms. */
  delayMs?: number;
}

/** `GET /api/v1/search`. The real implementation arrives with SV1. */
export interface SearchProvider {
  search: (query: string, options?: SearchOptions) => Promise<SearchResponse>;
}
