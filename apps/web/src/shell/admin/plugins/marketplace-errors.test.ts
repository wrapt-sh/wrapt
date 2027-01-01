import { ApiError, type ProblemDocument } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import {
  checkProblemCopy,
  marketplaceErrorMessage,
  refusalCopy,
  REFUSAL_CODES,
} from './marketplace-errors';
import type { MarketplaceProblem } from './marketplaces-api';

/** Every code of PL3b plan section 5, plus the checks upgrade adds. */
const PLAN_CODES = [
  'index_missing',
  'index_invalid',
  'index_signature_missing',
  'index_signature_invalid',
  'marketplace_keys_not_approved',
  'marketplace_keys_changed',
  'marketplace_id_taken',
  'marketplace_in_use',
  'marketplace_unavailable',
  'index_older',
  'index_number_reused',
  'source_not_allowed',
  'tag_missing',
  'tag_unsigned',
  'tag_signature_invalid',
  'commit_mismatch',
  'hash_mismatch',
  'manifest_missing',
  'manifest_invalid',
  'manifest_mismatch',
  'version_not_found',
  'version_yanked',
  'version_incompatible',
  'version_needs_newer_wrapt',
  'only_test_versions',
  'plugin_dependency_missing',
  'plugin_id_taken',
  'key_prefix_taken',
  'service_tier_unsupported',
  'first_party_managed',
  'permission_review_required',
  'fetch_failed',
  'archive_too_large',
  'plugin_dependent_incompatible',
  'directory_key_type_changed',
  'directory_key_removed',
];

function refused(moduleCode: string, extra: Record<string, unknown> = {}, status = 409): ApiError {
  const problem = {
    type: 'about:blank',
    title: 'Conflict',
    status,
    code: 'conflict',
    module_code: moduleCode,
    ...extra,
  } as ProblemDocument;
  return new ApiError({ kind: status === 409 ? 'conflict' : 'validation', status, problem });
}

describe('marketplaceErrorMessage: every refusal code has human copy', () => {
  it.each(PLAN_CODES)('%s has a title and a detail that name no internals', (code) => {
    const m = marketplaceErrorMessage(refused(code), 'do it');
    expect(m.code).toBe(code);
    expect(m.title.length).toBeGreaterThan(0);
    expect(m.detail.length).toBeGreaterThan(0);
    expect(m.uncertain).toBe(false);
    const text = `${m.title} ${m.detail}`;
    // No snake_case code, no stack or store words.
    expect(text).not.toMatch(/[a-z]+_[a-z_]+/);
    expect(text).not.toMatch(/sqlx|postgres|panic|exception|stack|ssh-keygen|undefined|null/i);
    expect(m.title).not.toBe("Couldn't do it");
  });

  it('lists every code of the plan in the copy table', () => {
    for (const code of PLAN_CODES) expect(REFUSAL_CODES).toContain(code);
    for (const code of REFUSAL_CODES) expect(refusalCopy(code)).not.toBeNull();
  });

  it('reads the code from `code` when there is no module_code', () => {
    const problem = {
      type: 'about:blank',
      title: 'x',
      status: 409,
      code: 'hash_mismatch',
    } as ProblemDocument;
    const m = marketplaceErrorMessage(
      new ApiError({ kind: 'conflict', status: 409, problem }),
      'install',
    );
    expect(m.code).toBe('hash_mismatch');
  });

  it('says which Wrapt a version needs, as the server answers it', () => {
    const detail = 'tasks 0.1.0 needs Wrapt >=0.2.0. This is Wrapt 0.1.3.';
    const m = marketplaceErrorMessage(refused('version_incompatible', { detail }), 'read the plan');
    expect(m.title).toBe('This version does not fit this Wrapt.');
    expect(m.detail).toBe(detail);
  });

  it('carries the new fingerprints of marketplace_keys_changed', () => {
    const m = marketplaceErrorMessage(
      refused('marketplace_keys_changed', {
        details: { fingerprints: ['SHA256:aaa', 'SHA256:bbb'] },
      }),
      'refresh',
    );
    expect(m.fingerprints).toEqual(['SHA256:aaa', 'SHA256:bbb']);
    expect(m.plan).toBeNull();
  });

  it('carries the plan of permission_review_required', () => {
    const plan = { plan_digest: 'abc123', plugin_id: 'acme.invoice-export' };
    const m = marketplaceErrorMessage(
      refused('permission_review_required', { details: plan }),
      'install',
    );
    expect(m.plan?.plan_digest).toBe('abc123');
    expect(m.fingerprints).toEqual([]);
  });

  it('answers an unknown failure with a generic sentence and says when the result is uncertain', () => {
    const lost = marketplaceErrorMessage(
      new ApiError({ kind: 'network', status: 0, message: 'down' }),
      'add the marketplace',
    );
    expect(lost.title).toBe("Couldn't add the marketplace");
    expect(lost.code).toBeNull();
    expect(lost.uncertain).toBe(true);
    const forbidden = marketplaceErrorMessage(
      new ApiError({
        kind: 'forbidden',
        status: 403,
        problem: { type: 'about:blank', title: 'f', status: 403, code: 'forbidden' },
      }),
      'add the marketplace',
    );
    expect(forbidden.detail).toBe("You can't add the marketplace.");
    expect(forbidden.uncertain).toBe(false);
  });
});

describe('checkProblemCopy', () => {
  const problem = (code: string, details: unknown = null) =>
    checkProblemCopy({ code, message: 'the words of the server', details } as MarketplaceProblem);

  it('names the numbers of a list that is too old or was published twice', () => {
    expect(problem('index_older', { found: 11, known: 12 }).detail).toMatch(
      /^It has the number 11, and Wrapt has number 12\. Nothing was changed\./,
    );
    expect(problem('index_number_reused', { serial: 12 }).detail).toMatch(
      /^Both have the number 12\. Nothing was changed\./,
    );
    expect(problem('index_older').detail).toMatch(/^Nothing was changed\./);
  });

  it('names the two programs that are needed, instead of blaming the network', () => {
    expect(problem('tool_missing').title).toBe('This server needs git and ssh-keygen.');
  });

  it('shows the words of the server for a reason it does not know', () => {
    expect(problem('something_new').detail).toBe('the words of the server');
  });
});
