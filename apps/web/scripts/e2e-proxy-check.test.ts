import { describe, expect, it } from 'vitest';
import { checkProxyLog, type ProxyRecord } from './e2e-proxy-check.ts';

const wsErr =
  '\u001b[2m4:33:34 AM\u001b[22m \u001b[31m\u001b[1m[vite]\u001b[22m\u001b[39m \u001b[31mws proxy error:\u001b[39m';
const wsSockErr =
  '\u001b[2m4:33:34 AM\u001b[22m \u001b[31m\u001b[1m[vite]\u001b[22m\u001b[39m \u001b[31mws proxy socket error:\u001b[39m';
const stack =
  'Error: read ECONNRESET\n    at TCP.onStreamRead (node:internal/stream_base_commons:216:20)';
const excerpt = `${wsErr}\n${stack}\n${wsSockErr}\n${stack}\n`;

function record(over: Partial<ProxyRecord> = {}): ProxyRecord {
  return {
    verdict: 'teardown',
    reason: 'browser closed first',
    url: '/api/v1/ws',
    errors: [
      { leg: 'backend', code: 'ECONNRESET' },
      { leg: 'browser', code: 'ECONNRESET' },
    ],
    ...over,
  };
}

describe('checkProxyLog', () => {
  it('accepts the CI excerpt when a teardown record explains both lines', () => {
    const r = checkProxyLog(excerpt, [record()]);
    expect(r.problems).toEqual([]);
    expect(r.ok).toBe(true);
    expect(r.ignored).toBe(2);
  });

  it('fails the same excerpt without records (fail closed)', () => {
    const r = checkProxyLog(excerpt, []);
    expect(r.ok).toBe(false);
    expect(r.problems.join('\n')).toMatch(/unexplained/);
  });

  it('fails an http proxy error', () => {
    const r = checkProxyLog(
      '[vite] http proxy error: /api/v1/bootstrap\nError: connect ECONNREFUSED\n',
      [record()],
    );
    expect(r.ok).toBe(false);
  });

  it('fails a record with verdict error', () => {
    const r = checkProxyLog(excerpt, [
      record(),
      record({ verdict: 'error', reason: 'reset while the browser was open', url: '/api/v1/ws' }),
    ]);
    expect(r.ok).toBe(false);
    expect(r.problems.join('\n')).toContain('reset while the browser was open');
  });

  it('fails when there are more lines than teardown errors on a leg', () => {
    const r = checkProxyLog(`${wsErr}\n${stack}\n${wsErr}\n${stack}\n`, [
      record({ errors: [{ leg: 'backend', code: 'ECONNRESET' }] }),
    ]);
    expect(r.ok).toBe(false);
    expect(r.problems.join('\n')).toMatch(/unexplained/);
  });

  it('fails a ws proxy bypass error line', () => {
    const r = checkProxyLog('[vite] ws proxy bypass error:\nError: boom\n', [record()]);
    expect(r.ok).toBe(false);
  });

  it('passes an empty log', () => {
    expect(checkProxyLog('', [])).toMatchObject({ ok: true, problems: [], ignored: 0 });
  });
});
