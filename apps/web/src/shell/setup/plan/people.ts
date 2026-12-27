/** The most people one call may invite: the server's limit, which a test compares. */
export const MAX_INVITES = 50;

/** One `@`, something before it, and a name with a dot after it: what the server checks. */
const EMAIL = /^[^\s@]+@[^\s@.]+(\.[^\s@.]+)+$/;

export const isEmail = (text: string): boolean => text.length <= 254 && EMAIL.test(text);

/** The addresses in the field, once each, and the first thing that is wrong with them. */
export function readInvites(text: string): { emails: string[]; problem: string | null } {
  const emails = [
    ...new Set(
      text
        .split(/[\s,;]+/)
        .map((part) => part.toLowerCase())
        .filter((part) => part !== ''),
    ),
  ];
  const wrong = emails.find((email) => !isEmail(email));
  if (wrong !== undefined) return { emails, problem: `"${wrong}" is not an email address.` };
  return {
    emails,
    problem:
      emails.length > MAX_INVITES
        ? `${String(emails.length)} addresses is too many: invite up to ${String(MAX_INVITES)} now, and the others later.`
        : null,
  };
}

/** One line of "Sign-in and people": how people get in, or who may join. */
export interface PeopleFact {
  id: string;
  icon: 'key' | 'globe' | 'team';
  title: string;
  line: string;
  pill: string;
  on: boolean;
}

/** What the server says about sign-in. Before there is a session it is `GET /auth/options`. */
export interface SignInFacts {
  password: boolean;
  providers: readonly { id: string; name: string }[];
  mode: 'invite' | 'domain' | 'approval' | 'closed';
  domains: readonly string[];
}

const JOIN: Record<SignInFacts['mode'], { pill: string; line: string }> = {
  invite: { pill: 'Invite only', line: 'Others need email first' },
  domain: { pill: 'Company domain', line: 'Anyone with an address at your company' },
  approval: { pill: 'Approval', line: 'People ask, an admin lets them in' },
  closed: { pill: 'Closed', line: 'Nobody can join until an admin changes it' },
};

/**
 * The three facts of the people screen, as the server has them (plan D8). Setup changes none of
 * them, so a server with its own provider, or another sign-up mode, shows that.
 */
export function peopleFacts({ password, providers, mode, domains }: SignInFacts): PeopleFact[] {
  const join = JOIN[mode];
  const methods: PeopleFact[] = providers.map(({ id, name }) => ({
    id,
    icon: 'globe',
    title: name,
    line: "Set in the server's configuration",
    pill: 'On',
    on: true,
  }));
  return [
    {
      id: 'password',
      icon: 'key',
      title: 'Password',
      line: 'Email and password',
      pill: password ? 'On' : 'Off',
      on: password,
    },
    ...(methods.length > 0
      ? methods
      : [
          {
            id: 'google',
            icon: 'globe' as const,
            title: 'Google',
            line: 'After setup, in Admin',
            pill: 'Later',
            on: false,
          },
        ]),
    {
      id: 'join',
      icon: 'team',
      title: 'Who may join',
      line:
        mode === 'domain' && domains.length > 0
          ? `Anyone with an address at ${domains.join(' or ')}`
          : join.line,
      pill: join.pill,
      on: false,
    },
  ];
}
