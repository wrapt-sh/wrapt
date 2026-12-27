#!/usr/bin/env node
// Third-party licence gate (OS1d, ADR-0114). Zero dependencies, Node 24, ESM.
//
//   node dev/licences/gate.mjs <format> <file> [--report-only] [--allowlist <path>]
//
// Formats: pnpm (`pnpm licenses list --json`), go (CSV `module,version,licence`, see
// go-report.tmpl), pip (`pip-licenses --format=json`), npm-lock (package-lock.json v3).
// Exit 0: clean (or --report-only). Exit 1: findings. Exit 2: bad usage, input or allow-list.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ECOSYSTEMS = ['js', 'go', 'pip', 'npm-lock'];
const FORMAT_ECOSYSTEM = { pnpm: 'js', go: 'go', pip: 'pip', 'npm-lock': 'npm-lock' };

class ConfigError extends Error {}

export function validateAllowlist(list) {
  if (!list || typeof list !== 'object' || typeof list.allowed !== 'object' || !list.allowed) {
    throw new ConfigError('allow-list: "allowed" object is required');
  }
  for (const [ecosystem, ids] of Object.entries(list.allowed)) {
    if (!ECOSYSTEMS.includes(ecosystem) || !Array.isArray(ids)) {
      throw new ConfigError(`allow-list: bad "allowed" entry for ecosystem "${ecosystem}"`);
    }
  }
  for (const [i, exception] of (list.exceptions ?? []).entries()) {
    const label = `allow-list: exception #${i + 1} (${exception?.name ?? '?'})`;
    if (!ECOSYSTEMS.includes(exception?.ecosystem)) {
      throw new ConfigError(`${label} has an unknown ecosystem "${exception?.ecosystem}"`);
    }
    if (!exception.name) throw new ConfigError(`${label} needs a name`);
    if (typeof exception.reason !== 'string' || exception.reason.trim() === '') {
      throw new ConfigError(`${label} needs a reason`);
    }
  }
}

// ---- SPDX expressions -------------------------------------------------------------------------

function tokenize(expression) {
  return expression
    .replaceAll('(', ' ( ')
    .replaceAll(')', ' ) ')
    .split(/\s+/)
    .filter(Boolean);
}

// or := and ("OR" and)*; and := with ("AND" with)*; with := atom ("WITH" id)?;
// atom := "(" or ")" | id. WITH exceptions are dropped: the base id decides.
export function evaluateExpression(expression, allowedIds) {
  const tokens = tokenize(expression);
  // SPDX identifiers match case-insensitively; pnpm reports some as "apache-2.0".
  allowedIds = new Set([...allowedIds].map((id) => id.toLowerCase()));
  let pos = 0;
  const peek = () => tokens[pos];
  const isOp = (word) => peek()?.toUpperCase() === word;

  function parseOr() {
    let value = parseAnd();
    while (isOp('OR')) {
      pos++;
      const right = parseAnd();
      value = value || right;
    }
    return value;
  }
  function parseAnd() {
    let value = parseWith();
    while (isOp('AND')) {
      pos++;
      const right = parseWith();
      value = value && right;
    }
    return value;
  }
  function parseWith() {
    const value = parseAtom();
    if (isOp('WITH')) {
      pos++;
      if (peek() === undefined || peek() === '(' || peek() === ')') {
        throw new Error('missing exception id after WITH');
      }
      pos++;
    }
    return value;
  }
  function parseAtom() {
    const token = peek();
    if (token === undefined) throw new Error('unexpected end of expression');
    if (token === '(') {
      pos++;
      const value = parseOr();
      if (peek() !== ')') throw new Error('missing )');
      pos++;
      return value;
    }
    if (token === ')' || ['AND', 'OR', 'WITH'].includes(token.toUpperCase())) {
      throw new Error(`unexpected "${token}"`);
    }
    pos++;
    return allowedIds.has(token.toLowerCase());
  }

  const result = parseOr();
  if (pos !== tokens.length) throw new Error(`unexpected "${tokens[pos]}"`);
  return result;
}

// ---- Checking ---------------------------------------------------------------------------------

function normalise(entry, aliases) {
  const raw = entry.licence;
  if (typeof raw !== 'string' || raw.trim() === '') return null;
  const lower = new Map(Object.entries(aliases).map(([k, v]) => [k.trim().toLowerCase(), v]));
  const alias = (value) => lower.get(value.trim().toLowerCase()) ?? value.trim();
  if (entry.ecosystem === 'pip' && raw.includes(';')) {
    // pip-licenses joins several classifiers with "; ": every one applies.
    return raw
      .split(';')
      .map((part) => alias(part))
      .map((part) => (/\s(AND|OR|WITH)\s/i.test(part) ? `(${part})` : part))
      .join(' AND ');
  }
  return alias(raw);
}

function matches(exception, entry) {
  return (
    exception.ecosystem === entry.ecosystem &&
    exception.name === entry.name &&
    (exception.version === undefined || exception.version === entry.version) &&
    (exception.licence === undefined || exception.licence === entry.licence)
  );
}

export function checkEntries(entries, list) {
  const exceptions = list.exceptions ?? [];
  const used = new Set();
  const findings = [];
  for (const entry of entries) {
    const exception = exceptions.find((candidate) => matches(candidate, entry));
    if (exception) {
      used.add(exception);
      continue;
    }
    const label = `${entry.ecosystem} ${entry.name}@${entry.version}`;
    const aliases = list.aliases?.[entry.ecosystem] ?? {};
    const expression = normalise(entry, aliases);
    if (expression === null) {
      findings.push(`${label}: licence missing or empty`);
      continue;
    }
    if (/^UNKNOWN$/i.test(expression) || /\bUNKNOWN\b/.test(expression)) {
      findings.push(`${label}: licence UNKNOWN`);
      continue;
    }
    const allowedIds = new Set(list.allowed?.[entry.ecosystem] ?? []);
    try {
      if (!evaluateExpression(expression, allowedIds)) {
        findings.push(`${label}: licence "${entry.licence}" is not allowed`);
      }
    } catch (error) {
      findings.push(`${label}: licence "${entry.licence}" cannot be read (${error.message})`);
    }
  }
  const warnings = exceptions
    .filter((exception) => !used.has(exception))
    .map(
      (exception) =>
        `unused exception: ${exception.ecosystem} ${exception.name}` +
        `${exception.version ? `@${exception.version}` : ''} (${exception.reason})`,
    );
  return { findings, warnings };
}

// ---- Input formats ----------------------------------------------------------------------------

const parsers = {
  pnpm(text) {
    const out = [];
    for (const [key, packages] of Object.entries(JSON.parse(text))) {
      for (const pkg of packages) {
        for (const version of pkg.versions ?? [undefined]) {
          out.push({ ecosystem: 'js', name: pkg.name, version, licence: pkg.license ?? key });
        }
      }
    }
    return out;
  },
  go(text) {
    return text
      .split('\n')
      .map((line) => line.trim())
      .filter(Boolean)
      .map((line) => {
        // Module paths contain no commas; the licence name is the rest of the line.
        const [name, version, ...rest] = line.split(',');
        return { ecosystem: 'go', name, version, licence: rest.join(',') };
      });
  },
  pip(text) {
    return JSON.parse(text).map((pkg) => ({
      ecosystem: 'pip',
      name: pkg.Name,
      version: pkg.Version,
      licence: pkg.License,
    }));
  },
  'npm-lock'(text) {
    const lock = JSON.parse(text);
    if (!(lock.lockfileVersion >= 2) || typeof lock.packages !== 'object' || lock.packages === null) {
      throw new ConfigError(
        'npm lockfile: lockfileVersion 2 or 3 with a "packages" table is required',
      );
    }
    const out = [];
    for (const [path, pkg] of Object.entries(lock.packages)) {
      if (path === '' || pkg.dev === true) continue;
      const name = path.slice(path.lastIndexOf('node_modules/') + 'node_modules/'.length);
      out.push({ ecosystem: 'npm-lock', name, version: pkg.version, licence: pkg.license });
    }
    return out;
  },
};

export function parseInput(format, text) {
  if (!parsers[format]) throw new ConfigError(`unknown format "${format}"`);
  return parsers[format](text);
}

// ---- CLI --------------------------------------------------------------------------------------

function main(argv) {
  const positional = [];
  let reportOnly = false;
  let allowlistPath = join(dirname(fileURLToPath(import.meta.url)), 'allowlist.json');
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--report-only') reportOnly = true;
    else if (argv[i] === '--allowlist') allowlistPath = argv[++i];
    else positional.push(argv[i]);
  }
  try {
    const [format, file] = positional;
    if (!format || !file || !FORMAT_ECOSYSTEM[format]) {
      throw new ConfigError(
        'usage: gate.mjs <pnpm|go|pip|npm-lock> <file> [--report-only] [--allowlist <path>]',
      );
    }
    const list = JSON.parse(readFileSync(allowlistPath, 'utf8'));
    validateAllowlist(list);
    const entries = parseInput(format, readFileSync(file, 'utf8'));
    // Only this run's ecosystem: exceptions of other ecosystems are not "unused" here.
    const scoped = {
      ...list,
      exceptions: (list.exceptions ?? []).filter((e) => e.ecosystem === FORMAT_ECOSYSTEM[format]),
    };
    const { findings, warnings } = checkEntries(entries, scoped);
    for (const warning of warnings) console.log(`WARN ${warning}`);
    for (const finding of findings) console.log(`FAIL ${finding}`);
    console.log(
      `${format}: ${entries.length} packages checked, ${findings.length} findings` +
        `${reportOnly ? ' (report only)' : ''}`,
    );
    return findings.length > 0 && !reportOnly ? 1 : 0;
  } catch (error) {
    console.error(`gate: ${error.message}`);
    return 2;
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  process.exitCode = main(process.argv.slice(2));
}
