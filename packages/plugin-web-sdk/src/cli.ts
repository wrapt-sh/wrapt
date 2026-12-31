#!/usr/bin/env node
/** The command for authors of plugins: `wrapt-plugin-web build` and `wrapt-plugin-web dev`. */
import { resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { buildPluginWeb, checkTypes } from './build/index.ts';
import { startDev } from './dev.ts';
import { SDK_VERSION } from './host.ts';

const HELP = `wrapt-plugin-web ${SDK_VERSION}

  wrapt-plugin-web build [--root web] [--out dist/web]
      Checks the types and builds the web part of the plugin's package.

  wrapt-plugin-web dev --wrapt <address> [--root web] [--port 5190]
      Shows the screens in a Wrapt that runs, and again after every change.

--root is the folder with manifest.ts and routes/. wrapt-plugin.json is in it, above it, or in
package/ next to it.
`;

/** Mistakes in a plugin and those that the bundler found: where we noticed them helps nobody. */
const textOf = (error: unknown): string => (error instanceof Error ? error.message : String(error));

async function main(): Promise<number> {
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: {
      root: { type: 'string', default: 'web' },
      out: { type: 'string', default: 'dist/web' },
      wrapt: { type: 'string' },
      port: { type: 'string', default: '5190' },
      help: { type: 'boolean', default: false },
    },
  });
  const root = resolve(values.root);
  const [command, ...more] = positionals;
  if (values.help || more.length > 0 || (command !== 'build' && command !== 'dev')) {
    console.log(HELP);
    return values.help ? 0 : 2;
  }
  if (command === 'build') {
    // Together: each takes a second or two, and an author wants to see all that is wrong.
    const [types, built] = await Promise.allSettled([
      checkTypes(root),
      buildPluginWeb({ root, outDir: values.out }),
    ]);
    const failed = [types, built].filter((result) => result.status === 'rejected');
    for (const { reason } of failed) {
      console.error(textOf(reason));
    }
    if (failed.length > 0) return 1;
    console.log(`Built for SDK ${SDK_VERSION} into ${resolve(values.out)}`);
    return 0;
  }
  if (values.wrapt === undefined) {
    console.error('Give the address of a Wrapt that runs: --wrapt http://localhost:8080');
    return 2;
  }
  const { url } = await startDev({
    root,
    wrapt: values.wrapt,
    port: Number(values.port),
    log: console.log,
  });
  console.log(`Open ${url}`);
  return 0;
}

try {
  process.exitCode = await main();
} catch (error) {
  console.error(textOf(error));
  process.exitCode = 1;
}
