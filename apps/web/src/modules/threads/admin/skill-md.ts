import type { SkillFile } from '../types';

/*
 * A skill's description lives in the frontmatter of its SKILL.md; the API has no separate field
 * (ADR-0094). The editor shows the description and the instructions apart and puts the file back
 * together on save, keeping the other frontmatter keys (`license`, `compatibility`, `metadata`)
 * exactly as they were.
 */

export const SKILL_MD = 'SKILL.md';

export interface SkillMdParts {
  /** The frontmatter lines of keys other than `name` and `description`, verbatim. */
  extra: string[];
  /** The instructions after the frontmatter, without the blank line that separates them. */
  body: string;
}

const KEY = /^([A-Za-z][A-Za-z0-9_-]*)\s*:/;

/** Splits a SKILL.md into its kept frontmatter lines and its body. Without a block, all is body. */
export function splitSkillMd(content: string): SkillMdParts {
  const lines = content.split('\n');
  if ((lines[0] ?? '').trimEnd() !== '---') return { extra: [], body: content };
  const close = lines.findIndex((line, i) => i > 0 && line.trimEnd() === '---');
  if (close < 0) return { extra: [], body: content };
  const extra: string[] = [];
  let keep = false;
  for (const line of lines.slice(1, close)) {
    const key = KEY.exec(line)?.[1];
    if (key !== undefined && !line.startsWith(' ')) keep = key !== 'name' && key !== 'description';
    // Indented and blank lines belong to the key above them.
    if (keep) extra.push(line);
  }
  const rest = lines.slice(close + 1);
  if ((rest[0] ?? '').trim() === '') rest.shift();
  return { extra, body: rest.join('\n') };
}

/** A frontmatter scalar: plain when that is unambiguous, else a double-quoted one on one line. */
export function yamlScalar(value: string): string {
  return /^[A-Za-z0-9][^:#"'\\\n\t]*$/.test(value) && value === value.trim()
    ? value
    : JSON.stringify(value);
}

/** `---\nname: X\ndescription: Y\n---\n\nbody`, the kept frontmatter lines after the description. */
export function buildSkillMd(
  name: string,
  description: string,
  body: string,
  extra: readonly string[] = [],
): string {
  const front = [
    `name: ${name}`,
    `description: ${yamlScalar(description.trim())}`,
    ...extra.filter((line) => line.trim() !== ''),
  ];
  return `---\n${front.join('\n')}\n---\n\n${body}`;
}

/** The frontmatter-free instructions of a SKILL.md, for the drawer. */
export const skillBody = (content: string): string => splitSkillMd(content).body;

/** "1.2 KB": the size of a file as the mockup writes it. */
export function kb(bytes: number): string {
  return `${(bytes / 1024).toFixed(1)} KB`;
}

/** The byte size of a text file. */
export const sizeOf = (file: Pick<SkillFile, 'content'>): number =>
  new TextEncoder().encode(file.content).length;

/** "Oct 29": the day a version was saved. */
export function skillDay(iso: string): string {
  return new Date(iso).toLocaleDateString('en', { month: 'short', day: 'numeric' });
}

const unquote = (raw: string): string => {
  const text = raw.trim();
  if (text.startsWith('"'))
    try {
      return (JSON.parse(text.replace(/\s+#.*$/, '')) as string).trim();
    } catch {
      return text.slice(1, text.lastIndexOf('"') > 0 ? text.lastIndexOf('"') : undefined);
    }
  if (text.startsWith("'")) return text.slice(1, text.lastIndexOf("'")).replace(/''/g, "'");
  return text.replace(/\s+#.*$/, '').trim();
};

/** The frontmatter `name` and `description` of a SKILL.md as far as the browser can tell (the server decides). */
export function readFrontmatter(content: string): { name: string; description: string } {
  const lines = content.split('\n');
  const out = { name: '', description: '' };
  if ((lines[0] ?? '').trimEnd() !== '---') return out;
  const close = lines.findIndex((line, i) => i > 0 && line.trimEnd() === '---');
  const block = lines.slice(1, close < 0 ? lines.length : close);
  for (const [i, line] of block.entries()) {
    const match = /^(name|description):\s*(.*)$/.exec(line);
    if (!match) continue;
    const raw = match[2] ?? '';
    if (match[1] === 'name') {
      out.name = unquote(raw);
      continue;
    }
    const continuation: string[] = [];
    for (const next of block.slice(i + 1)) {
      if (!next.startsWith(' ') && next.trim() !== '') break;
      if (next.trim() !== '') continuation.push(next.trim());
    }
    const first = /^[>|][+\-0-9]*$/.test(raw.trim()) ? '' : unquote(raw);
    out.description = [first, ...continuation].filter((p) => p !== '').join(' ');
  }
  return out;
}
