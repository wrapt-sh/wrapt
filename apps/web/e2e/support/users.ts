import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

interface FixturePerson {
  id: string;
  email: string;
  handle: string;
  name: string;
  role: string;
  password: string;
}

/** The committed people (`fixtures/people.json`), which `wrapt-server fixtures load` puts in the database. */
const fixtureFile = resolve(import.meta.dirname, '../../../../fixtures/people.json');
const people = JSON.parse(readFileSync(fixtureFile, 'utf8')) as FixturePerson[];

function person(name: string) {
  const found = people.find((p) => p.name === name);
  if (found === undefined) throw new Error(`${name} is not in ${fixtureFile}`);
  const initials = found.name
    .split(' ')
    .map((part) => part.slice(0, 1))
    .join('');
  return { ...found, initials } as const;
}

/** The fixture users: they sign in through the login page with their email and password. */
export const MAYA = person('Maya Lind');
export const TOM = person('Tom Becker');

const authDir = resolve(import.meta.dirname, '../../test-results/.auth');

/** Playwright `storageState` files written once by the global setup. */
export const MAYA_STATE = resolve(authDir, 'maya.json');
export const TOM_STATE = resolve(authDir, 'tom.json');
