import { describe, expect, it } from 'vitest';
import { threadSearchSchema } from './search-params';

describe('threadSearchSchema', () => {
  it('reads from as a TH-n key and drops anything else', () => {
    expect(threadSearchSchema.parse({ from: 'TH-12' }).from).toBe('TH-12');
    expect(threadSearchSchema.parse({ from: 'th-12' }).from).toBe('TH-12');
    expect(threadSearchSchema.parse({ from: 'T-12' }).from).toBeUndefined();
    expect(threadSearchSchema.parse({ from: 'nonsense' }).from).toBeUndefined();
    expect(threadSearchSchema.parse({ from: 7 }).from).toBeUndefined();
    expect(threadSearchSchema.parse({}).from).toBeUndefined();
  });

  it('no longer knows the starter param', () => {
    expect('starter' in threadSearchSchema.parse({ starter: 'task' })).toBe(false);
  });

  it('reads info=1 in its URL spellings and drops anything else', () => {
    for (const value of [1, '1', true, 'true'])
      expect(threadSearchSchema.parse({ info: value }).info).toBe(1);
    expect(threadSearchSchema.parse({ info: 0 }).info).toBeUndefined();
    expect(threadSearchSchema.parse({ info: 'maybe' }).info).toBeUndefined();
    expect(threadSearchSchema.parse({}).info).toBeUndefined();
  });

  it('reads owner=me and the agent include-list, in the URL spellings', () => {
    expect(threadSearchSchema.parse({ owner: 'me' }).owner).toBe('me');
    expect(threadSearchSchema.parse({ owner: 'someone' }).owner).toBeUndefined();
    expect(threadSearchSchema.parse({ agent: 'claude' }).agent).toEqual(['claude']);
    expect(threadSearchSchema.parse({ agent: ['claude', 'codex', 'claude'] }).agent).toEqual([
      'claude',
      'codex',
    ]);
    expect(threadSearchSchema.parse({ agent: [] }).agent).toBeUndefined();
    expect(threadSearchSchema.parse({ agent: '' }).agent).toBeUndefined();
    expect(threadSearchSchema.parse({ agent: 7 }).agent).toBeUndefined();
    expect(threadSearchSchema.parse({}).agent).toBeUndefined();
  });

  it('drops agent ids the API does not know, so a stale link still loads the list', () => {
    expect(threadSearchSchema.parse({ agent: ['codex', 'nope'] }).agent).toEqual(['codex']);
    expect(threadSearchSchema.parse({ agent: ['opencode', 'nope'] }).agent).toEqual(['opencode']);
    expect(threadSearchSchema.parse({ agent: 'nope' }).agent).toBeUndefined();
  });

  it('keeps subagent as a string and drops anything else', () => {
    expect(threadSearchSchema.parse({ subagent: 'toolu_01' }).subagent).toBe('toolu_01');
    expect(threadSearchSchema.parse({ subagent: 7 }).subagent).toBeUndefined();
    expect(threadSearchSchema.parse({}).subagent).toBeUndefined();
    expect(threadSearchSchema.parse({ mode: 'console', subagent: 'a' })).toMatchObject({
      mode: 'console',
      subagent: 'a',
    });
  });
});
