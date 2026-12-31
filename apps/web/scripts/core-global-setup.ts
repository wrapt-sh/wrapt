import { resolve } from 'node:path';
import { generateCore } from './route-gen.ts';

/** The module list and the route tree of the core (`.core/`), which are not committed. */
export default async function setup(): Promise<void> {
  await generateCore(resolve(import.meta.dirname, '..'));
}
