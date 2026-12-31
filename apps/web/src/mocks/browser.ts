import { setupWorker } from 'msw/browser';
import { boardsCollabHandlers } from './boards-collab';
import { collabHandlers } from './collab';
import { consoleGatewayHandler, mockConsoleScenario } from './console-gateway';
import { handlers } from './handlers';
import { wsHandlers } from './realtime';
import { seedMockCrmInbox, seedMockLoopInbox } from './inbox';
import { seedMockGoogleConnections } from './integrations';
import { seedMockLaptopWrapt } from './laptop-runners';
import {
  startMockCrmSetup,
  startMockProductSetup,
  startMockRevenueSetup,
  startMockWebSetup,
  type MockProductSetupScenario,
  type MockRevenueSetupScenario,
  type MockSetupScenario,
  type MockWebSetupScenario,
} from './plugin-setup';
import {
  addMockDependentPlugin,
  addMockFoundationPlugins,
  addMockServicePlugin,
  setMockPluginState,
} from './plugins';
import { seedCoreWorld } from './core-world';
import { installMockPlugins } from './installed';
import { mockLoops, seedMockRetiredPluginTool } from './loops';
import { seedMirrorNotes } from './notes';
import { countMockReads } from './reads';
import {
  seedMockCrmProposals,
  seedMockLoopProposals,
  seedMockMailProposals,
  seedMockNoteProposals,
} from './review';
import { addBurstFixtures } from './runner-servers';
import {
  mockThreads,
  seedMockGithubRepos,
  seedMockLocalModels,
  seedMockNoApiKeys,
  seedMockOnlyCodex,
  seedMockOpenCodeThread,
} from './threads';
import { widgetHandlers } from './widgets';
import { acknowledgeWorkerNotices } from './worker-notices';

/**
 * The worker answers the platform handlers, the sockets (realtime and collaboration) and the widget fixture API (journeys and
 * `dev:mock`; the app ships no widget UI, and the widget handlers stay out of `handlers` so the
 * path check against the API description is unaffected until KR7's `paths` exist).
 */
export const worker = setupWorker(
  ...handlers,
  ...widgetHandlers,
  ...wsHandlers,
  ...collabHandlers,
  ...boardsCollabHandlers,
);

/**
 * Starts the MSW service worker. Assets and anything else without a handler go to the network
 * (the Vite dev server), so only the API and the sign-in calls are mocked.
 */
export function startMockWorker(): Promise<void> {
  // The pictures of plugins that the page loads (`visual/plugins`).
  if (__WRAPT_CORE__) {
    try {
      installMockPlugins(localStorage.getItem('wrapt.mock.installed'));
    } catch {
      // No storage: no plugins.
    }
  }
  // The Notes agent-edit proposals (PC-12, PC-13) that the Notes mock's fixtures name.
  seedMockNoteProposals();
  // The mail draft PC-48 and the unknown-outcome PC-49 (ML2).
  seedMockMailProposals();
  // Visual builds that ask for it (the mail specs): Maya and Tom hold their own Google connection.
  try {
    if (localStorage.getItem('wrapt.mock.google') === 'connected') seedMockGoogleConnections();
  } catch {
    // No storage: the default mock, without the connections.
  }
  // The repository discovery specs (OV4h): a connected GitHub App installation.
  try {
    if (localStorage.getItem('wrapt.mock.github') === 'connected') seedMockGithubRepos();
  } catch {
    // No storage: the allow-list.
  }
  // The model picker specs (OS5b-1): the owner's case, only a ChatGPT account connected; or the
  // mockup's world, where OpenCode has no API key.
  try {
    const agents = localStorage.getItem('wrapt.mock.agents');
    if (agents === 'codex-only') seedMockOnlyCodex();
    if (agents === 'no-api-keys') seedMockNoApiKeys();
    if (agents === 'local-models') seedMockLocalModels();
  } catch {
    // No storage: every agent connected.
  }
  // The console of an OpenCode thread (OS5c-2). Off by default, so the other captures keep the same list.
  try {
    if (localStorage.getItem('wrapt.mock.opencode') === 'console') seedMockOpenCodeThread();
  } catch {
    // No storage: the default threads.
  }
  // A console gateway with the machine's tabs (OS5c-3). Off by default: the console's socket finds
  // no server, and the console shows its "connection lost" bar.
  const consoleScenario = mockConsoleScenario();
  if (consoleScenario !== null) worker.use(consoleGatewayHandler(consoleScenario));
  // The laptop runner specs (OV4d2): Wrapt on a computer with no stable address, and where its
  // dial of a new server stops. Off by default, so the other captures keep the same world.
  try {
    seedMockLaptopWrapt(
      localStorage.getItem('wrapt.mock.cloud'),
      localStorage.getItem('wrapt.mock.join'),
    );
  } catch {
    // No storage: Wrapt with a stable address.
  }
  // The plugin drawer's visual spec: a plugin that requires Analytics.
  try {
    const plugins = localStorage.getItem('wrapt.mock.plugins');
    if (plugins === 'dependent') addMockDependentPlugin();
    // The foundation specs (DR2b): a foundation with dependents; the same switched off.
    if (plugins === 'foundation') addMockFoundationPlugins();
    if (plugins === 'foundation-off') addMockFoundationPlugins(true);
    // The contact panel's specs: contacts open there while the CRM is off.
    if (plugins === 'crm-off') setMockPluginState('crm', 'disabled');
    // The service plugin specs (PL8-2): a healthy service with a panel, an unhealthy one, a new one.
    if (plugins === 'service') {
      addMockServicePlugin('acme.scoring');
      addMockServicePlugin('acme.enrich');
      addMockServicePlugin('acme.relay');
    }
  } catch {
    // No storage: the default plugin list.
  }
  // The loop dialog's plugin tools spec (PL8-4): a saved reference to a tool its plugin dropped.
  try {
    if (localStorage.getItem('wrapt.mock.loops') === 'plugin-tools') {
      seedMockRetiredPluginTool();
    }
  } catch {
    // No storage: the default loops.
  }
  // The temporary runner specs (OV5c): the burst servers and their runners. Off by default, so the
  // other captures keep the same world.
  try {
    if (localStorage.getItem('wrapt.mock.runners') === 'burst') addBurstFixtures();
  } catch {
    // No storage: the default runners.
  }
  // The setup of a plugin on first launch: a project in which nobody has opened the plugin yet.
  try {
    const setup = localStorage.getItem('wrapt.mock.setup');
    if (setup?.startsWith('crm') === true) startMockCrmSetup(setup as MockSetupScenario);
    if (setup?.startsWith('revenue') === true)
      startMockRevenueSetup(setup as MockRevenueSetupScenario);
    if (setup?.startsWith('web') === true) startMockWebSetup(setup as MockWebSetupScenario);
    if (setup?.startsWith('product') === true)
      startMockProductSetup(setup as MockProductSetupScenario);
  } catch {
    // No storage: every plugin is in use.
  }
  // The pages that mirror the mockup, for side-by-side screenshots (UI5 D13).
  seedMirrorNotes();
  if (__WRAPT_CORE__) seedCoreWorld();
  // `pnpm dev:mock` is the one place time runs: new threads walk their steps and agents answer.
  mockThreads.autoplay = true;
  started ??= start();
  return started;
}

/**
 * What `dev:mock` shows of Loops on top of the worker (D15): L-1's field proposals and L-4's post
 * drafts, the failed run of L-1 that `loops.run_failed` puts in the Inbox, and runs that play on
 * their own, and of the CRM (P5). Boot calls it for a dev session only, so journeys keep a clean inbox and review queue.
 */
export function seedLoopsDevMock(): void {
  if (__WRAPT_CORE__) {
    mockLoops.autoplay = true;
    return;
  }
  seedMockLoopProposals();
  seedMockLoopInbox();
  mockLoops.autoplay = true;
  // The CRM's Inbox items and review proposals (CC4b P5): `crm.field` on C-1, a deal close, a created company.
  seedMockCrmProposals();
  seedMockCrmInbox();
}

let started: Promise<void> | undefined;

async function start(): Promise<void> {
  countMockReads();
  // Before the worker's first notice: without the replies Chromium stops the worker after
  // 5 minutes and the mocks go silent (worker-notices.ts). An insecure context has no Service Worker
  // API; msw then falls back to patching fetch in the page, with no worker to answer.
  const container = navigator.serviceWorker as ServiceWorkerContainer | undefined;
  if (container) acknowledgeWorkerNotices(container);
  await worker.start({ onUnhandledFrame: 'bypass', quiet: true });
}
