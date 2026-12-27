import { describe, expect, it } from 'vitest';
import { parseAccount } from './WorkspaceParts';

describe('the account link of CRM usage evidence (review finding 8)', () => {
  it('opens the account the link the server emits names', () => {
    // `crates/modules/product/impl/src/signals.rs` emits this target for namespace `acme` and
    // account `acme/1`; the router decodes the query value before `parseAccount` reads it.
    const target = '/product/workspaces?account=acme%2Facme%2F1';
    const value = new URL(target, 'https://wrapt.example').searchParams.get('account');
    expect(parseAccount(value ?? undefined)).toEqual({ namespace: 'acme', accountId: 'acme/1' });
  });
});
