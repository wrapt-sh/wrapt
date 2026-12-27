import type {
  AnalyticsProperty,
  ChannelRule,
  ChannelRuleVersions,
  ChannelRules,
  ConsentPolicy,
  CreateAnalyticsProperty,
  CreatedProperty,
  NewWriteKey,
  SessionRebuild,
  SetConsentPolicy,
  UpdateAnalyticsProperty,
} from '@wrapt/api-client/platform';
import { auxQueryOptions, moduleRequest } from '../project-scope';
import { command } from '../api';
import {
  invalidateWebAdminProperties,
  invalidateWebChannelRules,
  invalidateWebSessionRebuilds,
} from '../invalidation';

/*
 * The data layer of the Web analytics admin section (DT5a A11/A12). The property admin routes
 * live under `/analytics/properties` (admins only, DT3a); the channel rules under `/web`. Reads
 * are auxiliary queries of the `web` family; each write refreshes its own families
 * (`../invalidation`).
 */

const PROPS = '/api/v1/analytics/properties' as const;
const RULES = '/api/v1/web/properties/{property}/channel-rules' as const;

export const adminPropertiesQuery = () =>
  auxQueryOptions<{ items: AnalyticsProperty[] }>({
    module: 'web',
    name: 'admin-properties',
    params: {},
    fetch: (signal) => moduleRequest<{ items: AnalyticsProperty[] }>('GET', PROPS, { signal }),
  });

export const channelRulesQuery = (property: string) =>
  auxQueryOptions<ChannelRules>({
    module: 'web',
    name: 'channel-rules',
    params: { property },
    fetch: (signal) =>
      moduleRequest<ChannelRules>('GET', RULES, { pathParams: { property }, signal }),
  });

export const channelVersionsQuery = (property: string) =>
  auxQueryOptions<ChannelRuleVersions>({
    module: 'web',
    name: 'channel-rule-versions',
    params: { property },
    fetch: (signal) =>
      moduleRequest<ChannelRuleVersions>('GET', `${RULES}/versions`, {
        pathParams: { property },
        signal,
      }),
  });

export const createProperty = (body: CreateAnalyticsProperty) =>
  command<CreatedProperty>('POST', PROPS, {
    pathParams: {},
    body,
    refresh: invalidateWebAdminProperties,
  });

export const updateProperty = (slug: string, version: number, body: UpdateAnalyticsProperty) =>
  command<AnalyticsProperty>('PATCH', `${PROPS}/{slug}`, {
    pathParams: { slug },
    body,
    version,
    refresh: invalidateWebAdminProperties,
  });

export const rotateBrowserKey = (slug: string) =>
  command<AnalyticsProperty>('POST', `${PROPS}/{slug}:rotateBrowserKey`, {
    pathParams: { slug },
    refresh: invalidateWebAdminProperties,
  });

export const createWriteKey = (slug: string, label: string) =>
  command<NewWriteKey>('POST', `${PROPS}/{slug}/write-keys`, {
    pathParams: { slug },
    body: { label },
    refresh: invalidateWebAdminProperties,
  });

export const revokeWriteKey = (slug: string, id: string) =>
  command<AnalyticsProperty>('POST', `${PROPS}/{slug}/write-keys/{id}:revoke`, {
    pathParams: { slug, id },
    refresh: invalidateWebAdminProperties,
  });

export const setConsentPolicy = (slug: string, body: SetConsentPolicy) =>
  command<ConsentPolicy>('POST', `${PROPS}/{slug}/consent-policies`, {
    pathParams: { slug },
    body,
    refresh: invalidateWebAdminProperties,
  });

/** Saves the whole rule list as the next version; `version` is the active one (`If-Match`). */
export const saveChannelRules = (property: string, version: number, rules: ChannelRule[]) =>
  command<ChannelRules>('POST', `${RULES}/versions`, {
    pathParams: { property },
    body: { rules },
    version,
    refresh: invalidateWebChannelRules,
  });

const REBUILDS = '/api/v1/web/properties/{property}/session-rebuilds' as const;

export const rebuildsQuery = (property: string) =>
  auxQueryOptions<{ items: SessionRebuild[] }>({
    module: 'web',
    name: 'session-rebuilds',
    params: { property },
    fetch: (signal) =>
      moduleRequest<{ items: SessionRebuild[] }>('GET', REBUILDS, {
        pathParams: { property },
        signal,
      }),
  });

/** Asks for the days `from` to `to` (both included) to be rebuilt under the rules active now. */
export const requestRebuild = (property: string, from: string, to: string) =>
  command<SessionRebuild>('POST', REBUILDS, {
    pathParams: { property },
    body: { from, to },
    refresh: invalidateWebSessionRebuilds,
  });
