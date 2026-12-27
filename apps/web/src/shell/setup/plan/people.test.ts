import { describe, expect, it } from 'vitest';
import { MAX_INVITES, peopleFacts, readInvites, type SignInFacts } from './people';

const server = (over: Partial<SignInFacts> = {}): SignInFacts => ({
  password: true,
  providers: [],
  mode: 'invite',
  domains: [],
  ...over,
});
const rows = (over?: Partial<SignInFacts>) =>
  peopleFacts(server(over)).map(({ title, pill }) => `${title}: ${pill}`);

describe('sign-in facts', () => {
  it('a new server: password on, Google later, invite only', () => {
    expect(rows()).toEqual(['Password: On', 'Google: Later', 'Who may join: Invite only']);
  });

  it('a server with its own provider and password off says so', () => {
    expect(rows({ password: false, providers: [{ id: 'acme', name: 'Acme SSO' }] })).toEqual([
      'Password: Off',
      'Acme SSO: On',
      'Who may join: Invite only',
    ]);
  });

  it.each([
    ['domain', 'Company domain'],
    ['approval', 'Approval'],
    ['closed', 'Closed'],
  ] as const)('the sign-up mode %s is %s', (mode, pill) => {
    expect(rows({ mode }).at(-1)).toBe(`Who may join: ${pill}`);
  });

  it('names the domains', () => {
    const facts = peopleFacts(server({ mode: 'domain', domains: ['a.example', 'b.example'] }));
    expect(facts.at(-1)?.line).toBe('Anyone with an address at a.example or b.example');
  });
});

describe('the invite field', () => {
  it('reads addresses however they are separated, once each', () => {
    expect(readInvites(' Lena@wrapt.example, omar@wrapt.example;\nlena@wrapt.example ')).toEqual({
      emails: ['lena@wrapt.example', 'omar@wrapt.example'],
      problem: null,
    });
    expect(readInvites(' \n ')).toEqual({ emails: [], problem: null });
  });

  it('names the first thing that is no address', () => {
    expect(readInvites('lena@wrapt.example omar').problem).toBe('"omar" is not an email address.');
  });

  it(`takes ${String(MAX_INVITES)} at once`, () => {
    const many = (n: number) =>
      Array.from({ length: n }, (_, i) => `p${String(i)}@wrapt.example`).join('\n');
    expect(readInvites(many(MAX_INVITES)).problem).toBeNull();
    expect(readInvites(many(MAX_INVITES + 1)).problem).toMatch(/too many/);
  });
});
