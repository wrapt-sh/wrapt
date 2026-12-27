import { describe, expect, it } from 'vitest';
import { buildSkillMd, kb, readFrontmatter, skillBody, splitSkillMd, yamlScalar } from './skill-md';

const DOC = `---
name: release-notes
description: Turn merged pull requests into notes
license: MIT
metadata:
  owner: docs
  team: web
---

# Release notes

Steps follow.
`;

describe('splitSkillMd', () => {
  it('returns the body after the frontmatter and keeps the other keys verbatim', () => {
    const parts = splitSkillMd(DOC);
    expect(parts.body).toBe('# Release notes\n\nSteps follow.\n');
    expect(parts.extra).toEqual(['license: MIT', 'metadata:', '  owner: docs', '  team: web']);
  });

  it('treats a file without a frontmatter block as all body', () => {
    expect(splitSkillMd('# Just text\n')).toEqual({ extra: [], body: '# Just text\n' });
    expect(splitSkillMd('---\nno close\n')).toEqual({ extra: [], body: '---\nno close\n' });
  });

  it('drops name and description with their continuation lines', () => {
    const parts = splitSkillMd('---\nname: a\ndescription: >\n  folded\n  text\n---\n\nbody');
    expect(parts).toEqual({ extra: [], body: 'body' });
  });
});

describe('buildSkillMd', () => {
  it('puts name, description, the kept keys and the body back together', () => {
    const parts = splitSkillMd(DOC);
    expect(
      buildSkillMd(
        'release-notes',
        'Turn merged pull requests into notes',
        parts.body,
        parts.extra,
      ),
    ).toBe(DOC);
  });

  it('writes the plain form the issue asks for', () => {
    expect(buildSkillMd('pr-checklist', ' Check a PR ', 'Do it.')).toBe(
      '---\nname: pr-checklist\ndescription: Check a PR\n---\n\nDo it.',
    );
  });

  it('quotes a description a plain scalar would misread', () => {
    expect(yamlScalar('Use when: asked')).toBe('"Use when: asked"');
    expect(yamlScalar('Say "hi" # now')).toBe('"Say \\"hi\\" # now"');
    expect(yamlScalar('- starts with a dash')).toBe('"- starts with a dash"');
    expect(yamlScalar('Plain words, with a comma.')).toBe('Plain words, with a comma.');
  });
});

describe('helpers', () => {
  it('reads the instructions of a SKILL.md for the drawer', () => {
    expect(skillBody(DOC).startsWith('# Release notes')).toBe(true);
  });
  it('writes sizes in kilobytes', () => {
    expect(kb(1229)).toBe('1.2 KB');
    expect(kb(0)).toBe('0.0 KB');
  });
});

describe('readFrontmatter', () => {
  it('reads plain, quoted and folded values', () => {
    expect(readFrontmatter(DOC)).toEqual({
      name: 'release-notes',
      description: 'Turn merged pull requests into notes',
    });
    expect(readFrontmatter('---\nname: "a-b"\ndescription: "Use when: asked"\n---\n')).toEqual({
      name: 'a-b',
      description: 'Use when: asked',
    });
    expect(
      readFrontmatter('---\nname: a\ndescription: >\n  folded\n  text\n---\n').description,
    ).toBe('folded text');
    expect(readFrontmatter('no block')).toEqual({ name: '', description: '' });
  });
});
