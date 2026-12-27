import { createConnection } from 'node:net';
import { once } from 'node:events';
import { pathToFileURL } from 'node:url';
import { encodeLine, LineDecoder } from './protocol.ts';
import type { Adapter, Command, StartCommand } from './protocol.ts';
import type { Emit } from './events.ts';
import { errorMessage, logFailure } from './log.ts';
import { AgentUnavailableError, loadClaudeSdk } from './claude-sdk.ts';

type AdapterFactory = (start: StartCommand, emit: Emit) => Adapter | Promise<Adapter>;
type DriverOptions = { socketPath: string; nonce: string; createAdapter?: AdapterFactory };

// Real SDKs are only loaded after a start command; importing adapters/tests spawns nothing.
const createRealAdapter: AdapterFactory = async (start, emit) => {
  if (start.agent === 'claude') {
    const [{ query }, { createClaudeAdapter }] = await Promise.all([
      loadClaudeSdk(), import('./claude.ts'),
    ]);
    return createClaudeAdapter(start, emit, query);
  }
  if (start.agent === 'opencode') {
    // OpenCode is its own binary: the chat speaks ACP (OS5c-1), the console HTTP (OS5c-2); no SDK to load.
    const { createOpenCodeConsole, recoverConsoles } = await import('./opencode-console.ts');
    await recoverConsoles(start, emit);
    if (start.console !== undefined) return createOpenCodeConsole(start, emit);
    const { createOpenCodeAdapter } = await import('./opencode.ts');
    return createOpenCodeAdapter(start, emit);
  }
  const [{ Codex }, { createCodexAdapter }] = await Promise.all([
    import('@openai/codex-sdk'), import('./codex.ts'),
  ]);
  return createCodexAdapter(start, emit, options => new Codex(options));
};

export async function runDriver(options: DriverOptions): Promise<0 | 1> {
  const socket = createConnection(options.socketPath);
  await once(socket, 'connect');
  const emit: Emit = line => { if (!socket.destroyed && !socket.writableEnded) socket.write(encodeLine(line)); };
  // Must precede every response, even when threadd sends commands on connect.
  emit({ t: 'hello', nonce: options.nonce, version: '0.0.0', agent: null });
  let adapter: Adapter | undefined;
  let stopping = false;
  let exitCode: 0 | 1 = 0;
  let commands = Promise.resolve();
  const factory = options.createAdapter ?? createRealAdapter;
  // Flush all preceding events before closing, without waiting for threadd's write half.
  const endSocket = () => socket.end(() => socket.destroy());

  const dispatch = async (command: Command): Promise<void> => {
    if (stopping) return;
    if (command.t === 'start') {
      if (adapter) {
        emit({ t: 'error', code: 'already_started', message: 'An agent is already started' });
        return;
      }
      try { adapter = await factory(command, emit); }
      catch (error) {
        if (!(error instanceof AgentUnavailableError)) throw error;
        // A missing fragment is final: report it once and end the session cleanly.
        stopping = true;
        emit({ t: 'error', code: error.code, message: error.message });
        endSocket();
        return;
      }
      void adapter.terminalFailure?.then(() => {
        if (stopping || socket.destroyed || socket.readableEnded) return;
        stopping = true;
        exitCode = 1;
        endSocket();
      });
      return;
    }
    if (command.t === 'stop') {
      stopping = true;
      try {
        if (adapter) await adapter.stop();
        else emit({ t: 'stopped' });
      } finally { endSocket(); }
      return;
    }
    if (!adapter) {
      emit({ t: 'error', code: 'not_started', message: 'Start an agent before sending commands' });
      return;
    }
    switch (command.t) {
      case 'send': await adapter.send(command); break;
      case 'interrupt': await adapter.interrupt(); break;
      case 'approve': await adapter.approve(command); break;
      case 'set_model': await adapter.setModel(command); break;
      case 'set_permission_mode': await adapter.setPermissionMode(command.mode); break;
    }
  };

  const decoder = new LineDecoder(command => {
    commands = commands.then(() => dispatch(command)).catch(error => {
      emit({ t: 'error', code: 'driver_error', message: errorMessage(error) });
    });
  }, emit);
  socket.on('data', chunk => decoder.push(chunk));
  // A socket error is observed by once(close), and must not become an uncaught error.
  try { await once(socket, 'close'); }
  finally {
    stopping = true;
    await commands;
    await adapter?.stop();
    socket.destroy();
  }
  return exitCode;
}

/**
 * `--catalog <claude|codex|opencode>` (plan OS5b-1 D1): one JSON line on stdout, exit 0 even when the listing
 * failed (the line says why); an unknown agent is a usage error (exit 2, nothing on stdout). `--local` adds the
 * models of a model server on this computer to OpenCode's (OS5d-1 D1).
 */
async function runCatalogMode(agent: string | undefined, local: boolean): Promise<void> {
  const { encodeCatalogLine, isCatalogAgent, listCatalog } = await import('./catalog.ts');
  if (!isCatalogAgent(agent)) {
    logFailure('unknown_catalog_agent');
    process.exitCode = 2;
    return;
  }
  const controller = new AbortController();
  const stop = () => controller.abort();
  process.once('SIGTERM', stop);
  process.once('SIGINT', stop);
  const line = encodeCatalogLine(await listCatalog(agent, { signal: controller.signal, local }));
  // Exit once the line is written: a child the listing could not reap must not keep the process alive.
  process.stdout.write(line + '\n', () => process.exit(0));
}

const isMain = Boolean(process.argv[1]) && import.meta.url === pathToFileURL(process.argv[1]!).href;
const catalogFlag = process.argv.indexOf('--catalog');
if (isMain && catalogFlag !== -1) {
  runCatalogMode(process.argv[catalogFlag + 1], process.argv.includes('--local')).catch(() => {
    logFailure('catalog_failed');
    process.exitCode = 1;
  });
} else if (isMain) {
  const socketPath = process.env.WRAPT_THREADD_SOCKET;
  const nonce = process.env.WRAPT_DRIVER_NONCE;
  if (!socketPath || !nonce) {
    logFailure('missing_driver_environment');
    process.exitCode = 1;
  } else {
    runDriver({ socketPath, nonce }).then(exitCode => {
      process.exitCode = exitCode;
    }).catch(() => {
      logFailure('driver_failed');
      process.exitCode = 1;
    });
  }
}
