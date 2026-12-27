/**
 * The names and descriptions of the server's setup steps on Home and in Admin, Instance. A step
 * the server lists that has no entry here (a later registry addition) is drawn from the server's
 * own title and description.
 */
export interface SetupCopy {
  title: string;
  description: string;
}

const SETUP_COPY: ReadonlyMap<string, SetupCopy> = new Map<string, SetupCopy>([
  [
    'instance',
    {
      title: 'Instance',
      description: 'Name this instance and check the address it runs at.',
    },
  ],
  [
    'sign_in',
    {
      title: 'Sign-in and people',
      description: 'How people sign in, who may join, and who to invite first.',
    },
  ],
  [
    'project',
    {
      title: 'First project',
      description: 'Everything lives in a project. Add the code its threads should work on.',
    },
  ],
  [
    'where',
    {
      title: 'Where Wrapt runs',
      description:
        'This Wrapt runs on this computer. For a team, or to reach it from anywhere, it runs on a server.',
    },
  ],
  [
    'plugins',
    {
      title: 'Plugins',
      description:
        'Choose what this Wrapt has. The preset for your case is applied. You can change this any time in Admin, Plugins.',
    },
  ],
  [
    'runner',
    {
      title: 'Where agents work',
      description: 'Each thread runs on a runner. Pick one now; add more later in Admin, Runners.',
    },
  ],
  [
    'ai',
    {
      title: 'AI accounts',
      description:
        'Threads use Claude Code, Codex or OpenCode. Connect the accounts they should use.',
    },
  ],
  [
    'mail',
    {
      title: 'Email',
      description: 'For invites, sign-in links and password resets.',
    },
  ],
]);

/** Title and description of a step: ours when the id is known, else the server's. */
export function copyOf({ id, title, description }: SetupCopy & { id: string }): SetupCopy {
  return SETUP_COPY.get(id) ?? { title, description };
}
