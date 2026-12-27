import type {
  Skill,
  SkillFile,
  SkillSummary,
  SkillVersion,
  SkillVersionSummary,
} from '@wrapt/api-client/platform';
import { MOCK_USERS } from './fixtures';
import { THREADS_BASE_TIME, uuid } from './threads-fixtures';

/*
 * The skills library of the mock API (ADR-0094): fictional library skills with their history, the
 * built-in image skills, and the same checks the server runs (`skills_format.rs`) so the editor's
 * inline errors can be tried without a backend. The people are the mock sign-in users.
 */

const DAY = 86_400_000;
const daysAgo = (n: number): string => new Date(THREADS_BASE_TIME - n * DAY).toISOString();

/** One library skill: its newest version number is `versions[0].version`. */
export interface SkillRecord {
  id: string;
  name: string;
  /** The entity version (ETag): grows by one on every save, restore and delete. */
  version: number;
  deleted_at: string | null;
  /** Newest first. */
  versions: SkillVersion[];
}

export const BUILTIN_SKILLS: readonly { name: string; description: string }[] = [
  {
    name: 'wrapt-context',
    description: 'Get company context from Wrapt before guessing, and cite the refs used',
  },
  { name: 'wrapt-writes', description: 'Read before changing anything in Wrapt through a tool' },
  { name: 'campaigns-plan', description: 'Read marketing campaigns and draft a plan for review' },
];

export const skillMd = (name: string, description: string, body: string): string =>
  `---\nname: ${name}\ndescription: ${description}\n---\n\n${body}`;

const RELEASE_NOTES_BODY = `# Release notes

Use this skill when asked to draft release notes for a version.

## Steps
- List the pull requests merged since the last tag with \`gh pr list\`.
- Group them as New, Improved and Fixed; drop refactors and test-only changes.
- Write one plain sentence per item, in the customer’s words, no ticket ids.
- Save the draft to \`docs/release-notes/<version>.md\` and open a pull request.

## Style
Short sentences. Start with the benefit. Follow \`templates/release-notes.md\`.
`;

const PR_CHECKLIST_BODY = `# Pull request checklist

Run this before you mark a pull request ready for review.

## Checks
- The change has a changelog entry when it is major.
- New behaviour has a test that failed before the fix.
- No secrets, no real customer data, only \`.example\` domains.
- Screens were compared with the mockup at 1440×900.

Report each check as pass, fail or not applicable.
`;

const INCIDENT_BODY = `# Incident summary

Use this skill after an incident is resolved.

## Steps
- Read the linked thread, the alert and the chat messages.
- Write what happened, who was affected, how long, and the fix.
- List follow-up tasks and link them.

Keep it under one page.
`;

const person = (index: number): string => MOCK_USERS[index]?.user.display_name ?? 'Maya Lind';

const digestOf = (files: readonly SkillFile[]): string => {
  // Not a real SHA-256: a stable 64-hex stand-in over path, flag and content.
  let h = 0x811c9dc5;
  const text = files
    .map((f) => `${f.path}\u0000${String(f.executable)}\u0000${f.content}`)
    .join('\n');
  for (let i = 0; i < text.length; i += 1) h = Math.imul(h ^ text.charCodeAt(i), 0x01000193) >>> 0;
  return h.toString(16).padStart(8, '0').repeat(8);
};

const sorted = (files: readonly SkillFile[]): SkillFile[] =>
  files
    .map((f) => ({ ...f, executable: f.executable ?? false }))
    // Byte order, as the server sorts (`SKILL.md` before `scripts/`).
    .sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));

const sizeOf = (files: readonly SkillFile[]): number =>
  files.reduce((n, f) => n + new TextEncoder().encode(f.content).length, 0);

/** One saved version of a skill, with the description read from the frontmatter. */
export function versionOf(
  version: number,
  files: readonly SkillFile[],
  note: string,
  at: string,
  by: string,
): SkillVersion {
  const list = sorted(files);
  const md = list.find((f) => f.path === 'SKILL.md')?.content ?? '';
  return {
    version,
    description: parseFrontmatter(md)?.description ?? '',
    digest: digestOf(list),
    change_note: note,
    size_bytes: sizeOf(list),
    file_count: list.length,
    created_at: at,
    created_by: by,
    files: list,
  };
}

const file = (path: string, content: string, executable = false): SkillFile => ({
  path,
  content,
  executable,
});

function record(
  n: number,
  name: string,
  description: string,
  body: string,
  extra: SkillFile[],
  history: { note: string; days: number; by: number }[],
): SkillRecord {
  // `history` is newest first; the versions are numbered from the oldest.
  const total = history.length;
  const versions = history.map((h, i) =>
    versionOf(
      total - i,
      [file('SKILL.md', skillMd(name, description, body)), ...extra],
      h.note,
      daysAgo(h.days),
      person(h.by),
    ),
  );
  return { id: uuid('f100', n), name, version: total, deleted_at: null, versions };
}

/** The fixture library: three library skills with history, as in the mockup. */
export function fixtureSkills(): SkillRecord[] {
  return [
    record(
      1,
      'release-notes',
      'Turn merged pull requests into customer-facing release notes',
      RELEASE_NOTES_BODY,
      [
        file(
          'templates/release-notes.md',
          '# Release {{version}}\n\n## New\n\n## Improved\n\n## Fixed\n',
        ),
        file('scripts/merged-prs.sh', '#!/bin/sh\ngh pr list --state merged --limit 50\n', true),
      ],
      [
        { note: 'Drop ticket ids from the output', days: 2, by: 0 },
        { note: 'Add the template file', days: 9, by: 0 },
        { note: 'First version', days: 17, by: 3 },
      ],
    ),
    record(
      2,
      'pr-checklist',
      'Check a pull request against the team’s review checklist before asking for review',
      PR_CHECKLIST_BODY,
      [],
      [
        { note: 'Add the mockup comparison check', days: 7, by: 3 },
        { note: 'First version', days: 15, by: 3 },
      ],
    ),
    record(
      3,
      'incident-summary',
      'Summarise an incident from the thread, logs and chat into a short write-up',
      INCIDENT_BODY,
      [file('templates/incident.md', '# Incident\n\n## What happened\n\n## Follow-ups\n')],
      [{ note: 'First version', days: 4, by: 1 }],
    ),
  ];
}

export const BUILTIN_UPDATED_AT = daysAgo(13);

export function summaryOf(rec: SkillRecord): SkillSummary {
  const latest = rec.versions[0];
  return {
    id: rec.id,
    name: rec.name,
    description: latest?.description ?? '',
    source: 'library',
    origin: null,
    latest_version: latest?.version ?? 1,
    version: rec.version,
    updated_at: latest?.created_at ?? null,
    updated_by: latest?.created_by ?? null,
    deleted_at: rec.deleted_at,
  };
}

export function builtinSummaries(): SkillSummary[] {
  return BUILTIN_SKILLS.map((b) => ({
    id: null,
    name: b.name,
    description: b.description,
    source: 'built_in',
    origin: 'harness',
    latest_version: null,
    version: null,
    updated_at: null,
    updated_by: null,
    deleted_at: null,
  }));
}

export function skillOf(rec: SkillRecord, content?: SkillVersion): Skill {
  const latest = rec.versions[0] as SkillVersion;
  const shown = content ?? latest;
  return {
    id: rec.id,
    name: rec.name,
    description: shown.description,
    version: rec.version,
    content_version: shown.version,
    latest_version: latest.version,
    digest: shown.digest,
    change_note: shown.change_note,
    files: shown.files.map((f) => ({ ...f })),
    updated_at: shown.created_at,
    updated_by: shown.created_by,
    deleted_at: rec.deleted_at,
  };
}

export function historyOf(rec: SkillRecord): SkillVersionSummary[] {
  return rec.versions.map((v) => {
    const row: Partial<SkillVersion> = { ...v };
    delete row.files;
    return row as SkillVersionSummary;
  });
}

// ---------------------------------------------------------------------------------------------
// The checks of `skills_format.rs`
// ---------------------------------------------------------------------------------------------

export interface FieldProblem {
  pointer: string;
  message: string;
}

const KEYS = ['name', 'description', 'license', 'compatibility', 'metadata'];

/** The frontmatter block of a SKILL.md: simple `key: value` lines, nothing else. */
export function parseFrontmatter(
  md: string,
): { name: string; description: string; keys: string[] } | null {
  const m = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?/.exec(md);
  if (!m) return null;
  const out: Record<string, string> = {};
  const keys: string[] = [];
  for (const line of (m[1] ?? '').split(/\r?\n/)) {
    const kv = /^([A-Za-z-]+):\s*(.*)$/.exec(line);
    if (!kv) continue;
    keys.push(kv[1] as string);
    out[kv[1] as string] = (kv[2] ?? '').replace(/^["'](.*)["']$/, '$1').trim();
  }
  return { name: out['name'] ?? '', description: out['description'] ?? '', keys };
}

export const validName = (name: string): boolean =>
  name.length <= 64 && /^[a-z0-9]+(-[a-z0-9]+)*$/.test(name);

/** The first problem of a file list, with the server's RFC 6901 pointer, or `null`. */
export function checkFiles(name: string, files: readonly SkillFile[]): FieldProblem | null {
  if (!validName(name))
    return {
      pointer: '/name',
      message: 'Use lowercase letters, digits and single hyphens, at most 64 characters.',
    };
  if (files.length < 1 || files.length > 30)
    return { pointer: '/files', message: 'Use 1 to 30 files.' };
  const seen = new Set<string>();
  for (const [i, f] of files.entries()) {
    const segments = f.path.split('/');
    if (
      f.path === '' ||
      f.path.startsWith('/') ||
      segments.length > 4 ||
      segments.some((s) => s === '' || s === '.' || s === '..')
    )
      return {
        pointer: `/files/${String(i)}/path`,
        message: 'Use a relative path of at most 4 segments.',
      };
    if (seen.has(f.path.toLowerCase()))
      return {
        pointer: `/files/${String(i)}/path`,
        message: 'Each path appears once, ignoring case.',
      };
    seen.add(f.path.toLowerCase());
    if (f.content.length > (f.path === 'SKILL.md' ? 64 * 1024 : 128 * 1024))
      return {
        pointer: `/files/${String(i)}/content`,
        message:
          f.path === 'SKILL.md' ? 'SKILL.md has at most 64 KiB.' : 'A file has at most 128 KiB.',
      };
  }
  const i = files.findIndex((f) => f.path === 'SKILL.md');
  if (i < 0) return { pointer: '/files', message: 'SKILL.md is required.' };
  const front = parseFrontmatter(files[i]?.content ?? '');
  const at = `/files/${String(i)}/content`;
  if (!front) return { pointer: at, message: 'SKILL.md starts with a frontmatter block.' };
  const bad = front.keys.find((k) => !KEYS.includes(k));
  if (bad !== undefined)
    return { pointer: at, message: `The frontmatter key ${bad} is not allowed.` };
  if (front.name !== name)
    return { pointer: at, message: 'The frontmatter name must equal the skill name.' };
  if (front.description === '')
    return { pointer: at, message: 'The frontmatter needs a description.' };
  if (front.description.length > 1024)
    return { pointer: at, message: 'The description has at most 1,024 characters.' };
  return null;
}

// ---------------------------------------------------------------------------------------------
// A small zip reader for `POST /skills:import` (stored and deflated entries, as `zip` and Finder write)
// ---------------------------------------------------------------------------------------------

async function inflateRaw(bytes: Uint8Array): Promise<Uint8Array> {
  const stream = new Blob([bytes as BlobPart])
    .stream()
    .pipeThrough(new DecompressionStream('deflate-raw'));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

/** The text files of a zip; a single top folder is unwrapped. Throws when it is not a zip. */
export async function readZipFiles(bytes: Uint8Array): Promise<SkillFile[]> {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let end = -1;
  for (let i = bytes.length - 22; i >= Math.max(0, bytes.length - 65_557); i -= 1)
    if (view.getUint32(i, true) === 0x06054b50) {
      end = i;
      break;
    }
  if (end < 0) throw new Error('not a zip');
  const count = view.getUint16(end + 10, true);
  let cursor = view.getUint32(end + 16, true);
  const decoder = new TextDecoder();
  const out: SkillFile[] = [];
  for (let n = 0; n < count; n += 1) {
    if (view.getUint32(cursor, true) !== 0x02014b50) throw new Error('not a zip');
    const method = view.getUint16(cursor + 10, true);
    const size = view.getUint32(cursor + 20, true);
    const nameLength = view.getUint16(cursor + 28, true);
    const extraLength = view.getUint16(cursor + 30, true);
    const commentLength = view.getUint16(cursor + 32, true);
    const mode = view.getUint32(cursor + 38, true) >>> 16;
    const local = view.getUint32(cursor + 42, true);
    const path = decoder.decode(bytes.subarray(cursor + 46, cursor + 46 + nameLength));
    cursor += 46 + nameLength + extraLength + commentLength;
    if (path.endsWith('/')) continue;
    const start = local + 30 + view.getUint16(local + 26, true) + view.getUint16(local + 28, true);
    const raw = bytes.subarray(start, start + size);
    const data = method === 0 ? raw : await inflateRaw(raw);
    out.push({ path, content: decoder.decode(data), executable: (mode & 0o111) !== 0 });
  }
  const top = out[0]?.path.split('/')[0];
  const wrapped =
    out.length > 0 && out.every((f) => f.path.includes('/') && f.path.split('/')[0] === top);
  return wrapped ? out.map((f) => ({ ...f, path: f.path.slice((top?.length ?? 0) + 1) })) : out;
}
