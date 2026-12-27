import { describe, expect, it } from 'vitest';
import {
  COPY_BODY_KEYS,
  copyAsMarkdown,
  copyAsPrompt,
  copyBranchName,
  copyId,
  copyTitle,
  copyTitleAsHtmlLink,
  copyTitleAsLink,
  makeCopyBody,
  taskUrl,
} from './copy';
import { branchName } from './branch';
import type { Task } from '../types';

const task = {
  id: '0190-task',
  key: 'T-1',
  number: 1,
  ref: 'T-1',
  url: '/tasks/T-1',
  title: 'Fix [login] <bug>',
  description_md: 'Users cannot sign in.',
  type: 'dev',
  priority: 'high',
  status: 'in_progress',
  status_category: 'started',
  parent: 'T-0',
  due_date: '2026-12-01',
  visibility: 'workspace',
  labels: [
    { id: 'l-1', name: 'auth', color: '#fff' },
    { id: 'l-2', name: 'p1', color: '#000' },
  ],
  assignee_id: 'u-1',
  idempotency_key: 'producer-key',
  source: { kind: 'agent' },
  ai_provenance: { model: 'x' },
  version: 7,
  rank: 'a0',
  subscribed: true,
  blocked: false,
} as unknown as Task;

describe('copy helpers', () => {
  it('builds an absolute task URL', () => {
    expect(taskUrl('T-1', 'https://wrapt.example')).toBe('https://wrapt.example/tasks/T-1');
    expect(taskUrl('T-1', 'https://wrapt.example/')).toBe('https://wrapt.example/tasks/T-1');
  });

  it('copies the id and the title', () => {
    expect(copyId(task)).toBe('T-1');
    expect(copyTitle(task)).toBe('Fix [login] <bug>');
  });

  it('escapes brackets in a Markdown link and HTML in an anchor', () => {
    const url = 'https://wrapt.example/tasks/T-1';
    expect(copyTitleAsLink(task, url)).toBe(`[T-1 Fix \\[login\\] <bug>](${url})`);
    expect(copyTitleAsHtmlLink(task, url)).toBe(`<a href="${url}">T-1 Fix [login] &lt;bug&gt;</a>`);
  });

  it('copies the branch name through branchName', () => {
    expect(copyBranchName(task)).toBe(branchName('T-1', task.title));
  });

  it('copies Markdown with the fields that are set and the description', () => {
    const md = copyAsMarkdown(task, 'https://wrapt.example/tasks/T-1', {
      assignee: 'Ada Example',
    });
    expect(md.startsWith('# T-1 Fix [login] <bug>\n')).toBe(true);
    expect(md).toContain('- Status: in_progress');
    expect(md).toContain('- Priority: high');
    expect(md).toContain('- Assignee: Ada Example');
    expect(md).not.toContain('Project');
    expect(md).toContain('- Tags: auth, p1');
    expect(md).toContain('- Due: 2026-12-01');
    expect(md).toContain('https://wrapt.example/tasks/T-1');
    expect(md.endsWith('Users cannot sign in.')).toBe(true);
  });

  it('omits unset fields and the assignee without a name', () => {
    const md = copyAsMarkdown(
      { ...task, labels: [], due_date: null, description_md: '' },
      'https://wrapt.example/tasks/T-1',
    );
    expect(md).not.toContain('Assignee');
    expect(md).not.toContain('Tags');
    expect(md).not.toContain('Due');
  });

  it('copies a prompt that tells the agent to read the task instead of guessing', () => {
    const prompt = copyAsPrompt(task, 'https://wrapt.example/tasks/T-1');
    expect(prompt).toContain('T-1');
    expect(prompt).toContain('Fix [login] <bug>');
    expect(prompt).toContain('https://wrapt.example/tasks/T-1');
    expect(prompt).toContain('Users cannot sign in.');
    expect(prompt).toMatch(/wrapt CLI|MCP/);
    expect(prompt).toMatch(/do not guess/i);
  });
});

describe('makeCopyBody', () => {
  it('drops the producer idempotency key, source and server metadata', () => {
    const body = makeCopyBody(task) as Record<string, unknown>;
    for (const forbidden of [
      'idempotency_key',
      'source',
      'ai_provenance',
      'status',
      'assignee_id',
      'id',
      'version',
      'key',
      'rank',
    ])
      expect(body).not.toHaveProperty(forbidden);
    expect(body.title).toBe('Copy of Fix [login] <bug>');
    expect(body.labels).toEqual(['auth', 'p1']);
  });

  it('has exactly the allowlisted keys', () => {
    expect(Object.keys(makeCopyBody(task)).sort()).toEqual([...COPY_BODY_KEYS].sort());
  });

  it('leaves out unset optional fields instead of sending null', () => {
    const body = makeCopyBody({
      ...task,
      parent: null,
      due_date: null,
    });
    expect(body).not.toHaveProperty('parent');
    expect(body).not.toHaveProperty('project_id');
    expect(body).not.toHaveProperty('due_date');
  });
});
