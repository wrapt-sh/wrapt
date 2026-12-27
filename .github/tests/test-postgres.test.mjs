// The test databases are thrown away with the job, so CI's Postgres runs without crash safety
// (ADR-0010). The decision was once written down and never made: every service must do it.
// Node built-ins only. Run: node --test .github/tests/test-postgres.test.mjs
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const dir = join(dirname(fileURLToPath(import.meta.url)), '..', 'workflows');
const RELAX = 'run: .github/scripts/relax-postgres.sh "${{ job.services.postgres.id }}"';

test('every job with a Postgres service turns its crash safety off before cargo runs', () => {
  const found = [];
  for (const file of readdirSync(dir).filter((f) => f.endsWith('.yml'))) {
    const text = readFileSync(join(dir, file), 'utf8').split('\n').filter((l) => !/^\s*#/.test(l)).join('\n');
    for (const part of text.slice(text.indexOf('\njobs:\n') + 7).split(/^(?= {2}[A-Za-z0-9_-]+:\s*$)/m)) {
      if (!/^ {8}image: postgres:/m.test(part)) continue;
      const id = `${file}:${/^ {2}([A-Za-z0-9_-]+):/.exec(part)[1]}`;
      found.push(id);
      const relax = part.indexOf(RELAX);
      assert.ok(relax > 0, `${id} runs relax-postgres.sh`);
      const cargo = part.search(/run: cargo |^ {10}cargo /m);
      assert.ok(cargo === -1 || relax < cargo, `${id} runs it before cargo`);
    }
  }
  assert.deepEqual(found, ['rust.yml:test', 'rust.yml:db']);
});
