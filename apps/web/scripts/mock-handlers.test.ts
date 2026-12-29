import { readFileSync } from 'node:fs';
import { AUTH_ROUTES, PROVISIONAL_PATHS } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';

/**
 * ADR-0025, D24: every handler path exists in the API description, which is the server's
 * generated `paths` plus the provisional platform paths and the `/auth/*` routes.
 */
// The mocks are app sources (DOM types), so this node-project test loads them at run time rather
// than adding `src/` to tsconfig.node.json.
interface MockHandlers {
  handlers: readonly unknown[];
  handlerPaths: () => string[];
}
const { handlers, handlerPaths } = (await import(
  new URL('../src/mocks/handlers.ts', import.meta.url).href
)) as MockHandlers;

const schema = readFileSync(
  new URL('../../../packages/api-client/src/generated/schema.ts', import.meta.url),
  'utf8',
);
/** The `paths` keys of the generated schema. */
const generated = [...schema.matchAll(/^ {2}'(\/[^']*)': \{/gm)].map((m) => m[1] as string);
/**
 * Server paths the mock does not serve: health, RUM, proposal withdrawal
 * and unsupported Tasks administration. Inbox, comments, saved views, preferences and batch
 * refs follow SV8a in mock mode (UI3).
 */
const NOT_MOCKED = new Set([
  // Seed packs (OS7c): REST and `wrapt seed apply` only; no screen applies a pack.
  '/api/v1/admin/seed-packs:apply',
  // Service tier (PL8-1): the plugin's own token publishes events and reads and writes its data;
  // no screen does. The Service section and the panel host (PL8-2) serve the other routes.
  '/api/v1/plugins/{id}/events',
  '/api/v1/plugins/{id}/data/{collection}',
  '/api/v1/plugins/{id}/data/{collection}/{key}',
  // Content-tier bundle (PL6-1): read by threads, the CLI and agents; no web screen reads it yet.
  '/api/v1/plugins/{id}/content',
  // Campaigns: the mock serves everything but the agent draft readout (decision 7 of CM3b).
  '/api/v1/campaigns/{key}/readouts:draft',
  // CRM pipeline summary (PF3): the layout will read it after PF4; the mock serves the board.
  '/api/v1/crm/pipelines/{slug}/summary',
  // The Directory merge dialog and candidates (DR5c): they wait until records can exist without
  // the CRM, so no handler mocks them yet. The peek, the undo and the purge preview are mocked.
  '/api/v1/directory/{ref}/candidates',
  '/api/v1/directory/{ref}:merge',
  // A plugin that runs as its own service sets its fields with its own token (DR6a); no screen does.
  '/api/v1/directory/{ref}/attributes',
  // The creation sources (DR6b): the server is ready, their settings screen is not built yet.
  '/api/v1/directory/sources',
  '/api/v1/directory/sources/{id}',
  '/api/v1/directory/sources/{id}:previewBackfill',
  '/api/v1/directory/sources/{id}:backfill',
  '/api/v1/directory/backfills/{id}',
  '/api/health',
  '/api/health/ready',
  '/api/v1/rum',
  // Desktop shell only (OS3i-2, ADR-0116): the notification title and the PAT's self-revoke are
  // read by the Tauri shell with its bearer token, never by the web app.
  '/api/v1/inbox/items/{id}/notification',
  '/api/v1/me/tokens:revokeCurrent',
  // The public version document is read by clients before sign-in (ADR-0116); no screen uses it.
  '/api/v1/version',
  // Per-person plugin preferences (PL2): a store for plugins' own screens, none of which exist yet.
  '/api/v1/me/plugin-prefs/{plugin_id}',
  '/api/v1/me/plugin-prefs/{plugin_id}/{key}',
  // Withdrawal has no UI in UI3b; the review queue serves every other proposals path.
  '/api/v1/review/proposals/{key}:withdraw',
  // Tasks administration and producer-only commands are not served by the screens' mocks.
  '/api/v1/tasks/{key}:clearSourceExcerpt',
  '/api/v1/tasks/labels/{id}',
  '/api/v1/tasks/labels/{id}:merge',
  '/api/v1/tasks/types/{key}',
  '/api/v1/tasks/{key}:moveToProject',
  '/api/v1/notes/{key}:moveToProject',
  // The managed local runner (OV2): the screens' mocks come with the wizard's API layer (OV1 B3).
  '/api/v1/admin/local-runner',
  '/api/v1/admin/local-runner:enable',
  '/api/v1/admin/local-runner:disable',
  // The global agent freeze (ADR-0009): an operator action with no screen yet.
  '/api/v1/admin/agents:freeze',
  '/api/v1/admin/agents:unfreeze',
  '/api/v1/admin/threads:freezeUser',
  '/api/v1/admin/threads:unfreezeUser',
  // Notes space administration with no screen in WK2b: removing, re-roling and archiving. (Adding
  // a member is a method of `/members`, whose GET the mock serves.)
  '/api/v1/notes/spaces/{id}/members/{user_id}',
  '/api/v1/notes/spaces/{id}:archive',
  // The JWKS is read by the console gateway, never by the SPA; the SSH certificate is issued to the
  // `wrapt` CLI; the preview open link is a browser redirect, not an SPA request.
  '/api/v1/auth/jwks',
  '/api/v1/threads/{key}/ssh-cert',
  '/api/v1/threads/{key}/previews/{port}/open',
  // The privacy admin API (SV7, ADR-0019) has no screen until PRD-00 SHL-FR-97.
  '/api/v1/admin/privacy/legal-holds',
  '/api/v1/admin/privacy/legal-holds/{id}:release',
  '/api/v1/admin/privacy/registry',
  '/api/v1/admin/privacy/requests',
  '/api/v1/admin/privacy/requests/{id}',
  '/api/v1/admin/privacy/requests/{id}:close',
  '/api/v1/admin/privacy/requests/{id}:reject',
  '/api/v1/admin/privacy/requests/{id}:retry',
  '/api/v1/admin/privacy/requests/{id}:verify',
  '/api/v1/admin/privacy/requests/{id}/export',
  '/api/v1/admin/privacy/retention',
  '/api/v1/admin/privacy/retention/{rule}',
  '/api/v1/admin/privacy/sweeps',
  // The analytics backend (DT3a) has no screens until DT6, so the mock does not serve it. The web
  // module's admin section (DT5a A11/A12) serves the property admin routes and the channel rules.
  '/api/v1/analytics/watermark',
  // The metric catalog and the query layer (DT4) have no screens until DT5 and DT6.
  // The Product screens (DT6a E2) mock the annotation registry, the catalog reads, the metric and
  // ad hoc queries, and the dashboard and insight reads; what stays is below.
  '/api/v1/analytics/catalog/metrics/{key}/versions',
  '/api/v1/analytics/catalog/metrics/{key}/versions/{n}',
  '/api/v1/analytics/catalog/metrics/{key}/usages',
  '/api/v1/analytics/catalog/metrics/{key}:certify',
  '/api/v1/analytics/catalog/metrics/{key}:deprecate',
  '/api/v1/analytics/experiments/{key}:evaluate',
  // The dashboard and insight writes (DT6a D2) wait for the editors in DT6b.
  '/api/v1/product/dashboards/{slug}:archive',
  '/api/v1/product/insights/{id}:archive',
  // The OAuth callback (SV3b) is where the provider sends the browser; it answers with a 303 to
  // /settings/connections and is never an SPA request.
  '/api/v1/integrations/oauth/callback',
  // CRM signal rules (CC5a): the rule settings have no screen in CC5b (a follow-up admin
  // section); the Signals tab, cards and the Revenue section use the other signals paths.
  '/api/v1/crm/signal-rules',
  '/api/v1/crm/signal-rules/{key}',
  // The A/B Tests backend (DT10a): DT10b B3 mocks the list, one experiment, its results and its
  // checklist, B4 the draft lifecycle and its writes; B6 the flags view (list, one flag, rules,
  // kill switch, archive, audit trail).
  '/api/v1/ab/attributes',
  '/api/v1/ab/layers',
  '/api/v1/ab/sdk-clients',
  '/api/v1/ab/sdk-clients/{client_key}/payload',
  '/api/v1/ab/sdk-clients/{client_key}:revoke',
  '/api/v1/ab/{key}/alerts/{id}:acknowledge',
  '/api/v1/ab/{key}:archive',
  '/api/v1/ab/{key}:iterate',
  '/api/v1/ab/{key}:refresh',
  '/api/v1/ab:import',
  // The Revenue API (DT7c-a) has no screens until DT7c-b, so the mock does not serve it.
  '/api/v1/revenue/builds',
  '/api/v1/revenue/cashflow',
  '/api/v1/revenue/churn',
  '/api/v1/revenue/cohorts',
  '/api/v1/revenue/customers',
  '/api/v1/revenue/customers/{source}/{customer_id}',
  '/api/v1/revenue/customers/{source}/{customer_id}:acceptSuggestion',
  '/api/v1/revenue/customers/{source}/{customer_id}:link',
  '/api/v1/revenue/customers/{source}/{customer_id}:unlink',
  '/api/v1/revenue/exclusions',
  '/api/v1/revenue/exclusions/{id}',
  '/api/v1/revenue/mapping/unmapped',
  '/api/v1/revenue/metered',
  '/api/v1/revenue/methodology',
  '/api/v1/revenue/methodology/changes',
  '/api/v1/revenue/movements',
  '/api/v1/revenue/movements/activities',
  '/api/v1/revenue/movements/largest',
  '/api/v1/revenue/mrr',
  '/api/v1/revenue/mrr-overrides',
  '/api/v1/revenue/mrr-overrides/{id}',
  '/api/v1/revenue/price-overrides',
  '/api/v1/revenue/price-overrides/{id}',
  '/api/v1/revenue/seat-settings/{source}',
  '/api/v1/revenue/segments',
  '/api/v1/revenue/segments/{id}',
  '/api/v1/revenue/sources',
  '/api/v1/revenue/sources/{key}:backfill',
  '/api/v1/revenue/sources/{key}:pause',
  '/api/v1/revenue/sources/{key}:pull',
  '/api/v1/revenue/sources/{key}:replay',
  '/api/v1/revenue/sources/{key}:resume',
  '/api/v1/revenue/status',
  '/api/v1/revenue/summary',
]);

/**
 * Routes of a server change that is built after the mock (OV2, ADR-0123 section 3): the managed
 * local runner. The mock serves them so the wizard can be built first; once the generated schema
 * has them this list is redundant and can go.
 */
const PENDING_SERVER_PATHS = [
  '/api/v1/admin/local-runner',
  '/api/v1/admin/local-runner:enable',
  '/api/v1/admin/local-runner:disable',
];

/**
 * The move protocol's anonymous status route of a receiving target (ADR-0125 section 5); it is
 * deliberately not in the OpenAPI document.
 */
const MOVE_PROTOCOL_PATHS = ['/api/move/v1/status'];

/**
 * The way back on a new local Wrapt (OV4g, ADR-0125 section 5): the app serves these setup routes
 * itself (`crates/apps/app/src/relocation/reverse.rs`), so they are neither in the OpenAPI
 * document nor in AUTH_ROUTES, which mirrors the identity router.
 */
const MOVE_IN_PATHS = ['/auth/setup/move-in', '/auth/setup/move-in:stop'];

describe('MSW handlers', () => {
  const known = new Set<string>([
    ...generated,
    ...PROVISIONAL_PATHS,
    ...AUTH_ROUTES,
    ...PENDING_SERVER_PATHS,
    ...MOVE_PROTOCOL_PATHS,
    ...MOVE_IN_PATHS,
  ]);

  it('reads the generated paths', () => {
    expect(generated).toContain('/api/v1/bootstrap');
    expect(generated).not.toContain('/api/v1/widgets/{key}');
  });

  it('only handle paths of the server document, PROVISIONAL_PATHS or AUTH_ROUTES', () => {
    const unknown = handlerPaths().filter((path) => !known.has(path));
    expect(unknown).toEqual([]);
  });

  it('cover every provisional path and every generated /api/v1 path the mock serves', () => {
    const handled = new Set(handlerPaths());
    const wanted = [
      ...PROVISIONAL_PATHS.filter((p) => !NOT_MOCKED.has(p)),
      ...generated.filter((p) => p.startsWith('/api/v1/') && !NOT_MOCKED.has(p)),
    ];
    expect(wanted.filter((path) => !handled.has(path))).toEqual([]);
  });

  it('serve the cloud runner paths (servers, options, choices, destroy check, purge, destroy, Helm token, join address) and mark none NOT_MOCKED', () => {
    const paths = [
      '/api/v1/admin/runner-servers',
      '/api/v1/admin/runner-servers/options',
      '/api/v1/admin/runner-servers/digitalocean/choices',
      '/api/v1/admin/runner-servers/{id}',
      '/api/v1/admin/runner-servers/{id}/destroy-check',
      '/api/v1/admin/runner-servers/{id}:destroy',
      '/api/v1/admin/runner-servers/{id}:purge',
      '/api/v1/admin/runner-pairing-tokens:helm',
      '/api/v1/admin/runner-pairing-tokens/{id}:address',
      '/api/v1/admin/runner-pairing-tokens/{id}/join',
    ];
    for (const path of paths) {
      expect(generated).toContain(path);
      expect(NOT_MOCKED.has(path)).toBe(false);
      expect(handlerPaths()).toContain(path);
    }
  });

  it('serve the CRM pricing paths (CP0 catalog, CP1 pricing) and mark none NOT_MOCKED', () => {
    const paths = [
      '/api/v1/revenue/catalog/prices',
      '/api/v1/revenue/catalog/prices/{price_id}',
      '/api/v1/revenue/catalog/products',
      '/api/v1/crm/pipelines/{slug}:previewPricing',
      '/api/v1/crm/pipelines/{slug}:linkDeals',
      '/api/v1/crm/pipelines/{slug}/stage-hints',
    ];
    for (const path of paths) {
      expect(generated).toContain(path);
      expect(NOT_MOCKED.has(path)).toBe(false);
      expect(handlerPaths()).toContain(path);
    }
  });

  it('serve the four generated outreach paths (ADR-0110), the send path with both methods, and mark none NOT_MOCKED', () => {
    const paths = [
      '/api/v1/outreach/drafts',
      '/api/v1/outreach/drafts/{key}',
      '/api/v1/outreach/messages',
      '/api/v1/outreach/messages/{id}',
    ];
    for (const path of paths) {
      expect(generated).toContain(path);
      expect(NOT_MOCKED.has(path)).toBe(false);
      expect(handlerPaths()).toContain(path);
    }
    expect(handlerPaths().filter((p) => p === '/api/v1/outreach/messages')).toHaveLength(2);
  });

  it('serve the two marketplace reads of PL3b-3 (pending builds, usage) and mark none NOT_MOCKED', () => {
    const paths = ['/api/v1/marketplaces/{id}/pending-builds', '/api/v1/marketplaces/{id}/usage'];
    for (const path of paths) {
      expect(generated).toContain(path);
      expect(NOT_MOCKED.has(path)).toBe(false);
      expect(handlerPaths()).toContain(path);
    }
  });

  it('serve the setup wizard paths (OS6g-1) and mark none NOT_MOCKED', () => {
    const paths = [
      '/api/v1/admin/instance',
      '/api/v1/admin/instance/steps',
      '/api/v1/admin/instance/steps/{id}:complete',
      '/api/v1/admin/instance/checklist',
      '/api/v1/admin/instance/presets',
      '/api/v1/admin/instance/presets/{id}:apply',
      '/api/v1/admin/instance/setup:complete',
      '/api/v1/admin/auth-providers',
      '/api/v1/admin/auth-providers/{id}:enable',
      '/api/v1/admin/auth-providers/{id}:disable',
      '/api/v1/admin/signup',
      '/api/v1/admin/demo',
      '/api/v1/admin/demo:apply',
      '/api/v1/admin/demo:remove',
    ];
    for (const path of paths) {
      expect(generated).toContain(path);
      expect(NOT_MOCKED.has(path)).toBe(false);
      expect(handlerPaths()).toContain(path);
    }
  });

  it('serve the account and sign-in admin paths (OS6g-2) and mark none NOT_MOCKED', () => {
    const paths = [
      '/api/v1/me/password',
      '/api/v1/me/password:change',
      '/api/v1/me/sign-in-methods',
      '/api/v1/me/sign-in-methods/{id}',
      '/api/v1/me/sign-in-methods/{slug}:link',
      '/api/v1/admin/users/{id}/password-reset-link',
      '/api/v1/admin/auth-providers',
      '/api/v1/admin/auth-providers/{id}',
      '/api/v1/admin/auth-providers/{id}:setSecret',
      '/api/v1/admin/signup-requests',
      '/api/v1/admin/signup-requests/{id}:approve',
      '/api/v1/admin/signup-requests/{id}:deny',
      '/api/v1/admin/instance/steps/{id}:dismiss',
      '/api/v1/admin/instance/steps/{id}:reopen',
    ];
    for (const path of paths) {
      expect(generated).toContain(path);
      expect(NOT_MOCKED.has(path)).toBe(false);
      expect(handlerPaths()).toContain(path);
    }
    // The provider path serves a read and a change; the collection serves a read and a create.
    expect(handlerPaths().filter((p) => p === '/api/v1/admin/auth-providers/{id}')).toHaveLength(2);
    expect(handlerPaths().filter((p) => p === '/api/v1/admin/auth-providers')).toHaveLength(2);
  });

  it('serve the provider test path (OS6g-3) and mark it not NOT_MOCKED', () => {
    const path = '/api/v1/admin/auth-providers:test';
    expect(generated).toContain(path);
    expect(NOT_MOCKED.has(path)).toBe(false);
    expect(handlerPaths()).toContain(path);
  });

  it('serve the passkey paths (OS6h) and mark none NOT_MOCKED', () => {
    const paths = ['/api/v1/me/passkeys', '/api/v1/me/passkeys/{id}'];
    for (const path of paths) {
      expect(generated).toContain(path);
      expect(NOT_MOCKED.has(path)).toBe(false);
      expect(handlerPaths()).toContain(path);
    }
    for (const path of [
      '/auth/passkey/authenticate/start',
      '/auth/passkey/authenticate/finish',
      '/auth/passkey/register/start',
      '/auth/passkey/register/finish',
      '/auth/passkey/step-up/start',
      '/auth/passkey/step-up/finish',
    ]) {
      expect(AUTH_ROUTES).toContain(path);
      expect(handlerPaths()).toContain(path);
    }
  });

  it('serve the public auth routes the sign-in pages call', () => {
    for (const path of [
      '/auth/options',
      '/auth/password/sign-in',
      '/auth/password/reset-request',
      '/auth/password/reset',
      '/auth/signup/request',
      '/auth/signup/confirm',
      '/auth/setup/exchange',
      '/auth/setup/session',
      '/auth/setup/admin',
      '/auth/invite/password',
    ]) {
      expect(handlerPaths()).toContain(path);
    }
  });

  it('have at least a handler per platform path', () => {
    expect(handlers.length).toBeGreaterThanOrEqual(PROVISIONAL_PATHS.length);
  });
});
