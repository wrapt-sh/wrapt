import { describe, expect, it } from 'vitest';
import { runnerLimits, type RunnerSummary } from './runner-limits';

const docker: RunnerSummary = {
  name: 'default',
  kind: 'docker',
  isolation: 'container',
  persistence: 'volume',
  snapshots: true,
  docker_in_thread: 'sysbox',
  egress: 'open',
};

describe('runnerLimits', () => {
  it('lists open egress for Docker and stays neutral', () => {
    expect(runnerLimits(docker)).toEqual({
      tone: 'neutral',
      limits: ['No egress control'],
      note: null,
    });
  });

  it('lists a Kubernetes runner without snapshots as neutral', () => {
    const r = runnerLimits({
      ...docker,
      name: 'k8s-staging',
      kind: 'k8s',
      egress: 'policy',
      snapshots: false,
    });
    expect(r).toEqual({ tone: 'neutral', limits: ['No snapshots'], note: null });
  });

  it('has no limits for a snapshot-capable runner with controlled egress', () => {
    expect(runnerLimits({ ...docker, egress: 'policy' })).toEqual({
      tone: 'neutral',
      limits: [],
      note: null,
    });
  });

  it('lists no Docker in the thread and a directory persistence', () => {
    const r = runnerLimits({
      ...docker,
      egress: 'policy',
      docker_in_thread: 'none',
      persistence: 'directory',
    });
    expect(r.limits).toEqual(['No Docker in thread', 'A directory, not a volume']);
    expect(r.tone).toBe('neutral');
  });

  it('warns for a host runner as the server user and explains the file access', () => {
    const r = runnerLimits({
      name: 'host-mac',
      kind: 'host',
      egress: 'policy',
      runs_as: 'server-user',
    });
    expect(r).toEqual({
      tone: 'warn',
      limits: ['Runs as the server’s user'],
      note: 'Runs as the server’s user with its files.',
    });
  });

  it('warns for a host runner with an agent user and names the user in the note', () => {
    const r = runnerLimits({
      name: 'host-build',
      kind: 'host',
      isolation: 'process',
      persistence: 'directory',
      snapshots: false,
      docker_in_thread: 'none',
      egress: 'open',
      runs_as: 'ci-agent',
    });
    expect(r.tone).toBe('warn');
    expect(r.note).toBe('Runs as ci-agent, not as the server.');
    expect(r.limits).toEqual([
      'Runs as ci-agent',
      'No egress control',
      'No snapshots',
      'No Docker in thread',
      'A directory, not a volume',
      'Process isolation',
    ]);
  });

  it('warns for process isolation alone', () => {
    const r = runnerLimits({ ...docker, egress: 'policy', isolation: 'process' });
    expect(r).toEqual({ tone: 'warn', limits: ['Process isolation'], note: null });
  });

  it('gives no limits for fields that are absent', () => {
    expect(runnerLimits({ name: 'lab-docker', kind: 'docker', egress: 'policy' })).toEqual({
      tone: 'neutral',
      limits: [],
      note: null,
    });
  });

  it('gives no note for a container runner even with a runs_as value', () => {
    expect(runnerLimits({ ...docker, runs_as: 'server-user' }).note).toBeNull();
  });
});
