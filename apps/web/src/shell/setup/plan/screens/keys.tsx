import type { ReactNode } from 'react';
import { Command, OutLink } from '../../look/parts';
import type { AiCard } from '../credentials';

/** Whose key OpenCode gets. */
export type KeyVendor = 'anthropic' | 'openai';

export interface KeyStep {
  text: ReactNode;
  detail?: ReactNode;
  /** A command to copy, or a page to open. */
  extra?: ReactNode;
}

export interface KeyGuide {
  title: string;
  sub: string;
  steps: readonly KeyStep[];
  note: string;
  /** The button that closes the guide and puts the cursor in the field. */
  done: string;
}

const OPENCODE = {
  title: 'Get an API key for OpenCode',
  sub: 'From Anthropic or OpenAI. One key is enough.',
  done: 'Paste the key',
};

/**
 * The steps on the vendors' own pages, checked against their documentation on 2026-12-18. Check
 * them again in a release that touches them.
 */
const OPENCODE_GUIDE: Record<KeyVendor, KeyGuide> = {
  anthropic: {
    ...OPENCODE,
    steps: [
      {
        text: 'Open the Claude Console and sign in, or create an account.',
        extra: <OutLink href="https://platform.claude.com/keys/api-keys">Open API keys</OutLink>,
      },
      {
        text: (
          <>
            Press <b>Create key</b>.
          </>
        ),
        detail: (
          <>
            If it first offers other ways to connect, choose <b>Somewhere else</b>. No such button?
            Ask an admin of your organization.
          </>
        ),
      },
      {
        text: 'Name it Wrapt and choose when it expires.',
        detail: 'The date cannot be changed later. Paste a new key before then.',
      },
      {
        text: 'Copy the key.',
        detail: (
          <>
            It starts with <span className="mono">sk-ant-</span> and is shown only once.
          </>
        ),
      },
    ],
    note: 'Anthropic bills the key per use. A Claude plan does not cover it, so the account needs credits.',
  },
  openai: {
    ...OPENCODE,
    steps: [
      {
        text: 'Open the OpenAI platform and sign in, or create an account.',
        detail: 'A new account confirms a phone number.',
        extra: <OutLink href="https://platform.openai.com/api-keys">Open API keys</OutLink>,
      },
      { text: 'Create a secret key and name it Wrapt.' },
      {
        text: 'Copy the key.',
        detail: (
          <>
            It starts with <span className="mono">sk-</span> and is shown only once.
          </>
        ),
      },
      {
        text: 'Check that the account has credits.',
        extra: (
          <OutLink href="https://platform.openai.com/settings/organization/billing/overview">
            Open billing
          </OutLink>
        ),
      },
    ],
    note: 'OpenAI bills the key per use, separately from a ChatGPT plan.',
  },
};

const LOGIN_GUIDE: Record<Exclude<AiCard, 'opencode'>, KeyGuide> = {
  claude: {
    title: 'Get a token from Claude Code',
    sub: 'It uses your Claude plan: Pro, Max, Ultra, Team or Enterprise.',
    steps: [
      {
        text: 'Run this in a terminal on a computer that has Claude Code.',
        extra: <Command text="claude setup-token" />,
      },
      { text: 'Approve it in the browser window that opens.' },
      { text: 'Copy the token the terminal prints.', detail: 'It is not saved anywhere else.' },
    ],
    note: 'The token works for a year. Wrapt stores it encrypted.',
    done: 'Paste the token',
  },
  // A login of its own: Codex's refresh tokens work once, so the same auth.json in two places
  // signs one of them out (ADR-0123; the desktop app does the same).
  codex: {
    title: 'Get a login from Codex',
    sub: 'It uses your ChatGPT plan. Your own Codex login stays as it is.',
    steps: [
      {
        text: 'Sign in to Codex once more, just for Wrapt.',
        extra: (
          <Command
            text={`mkdir -p ~/.codex-wrapt && CODEX_HOME=~/.codex-wrapt codex login -c 'cli_auth_credentials_store="file"'`}
          />
        ),
      },
      {
        text: 'Show the new login and copy all of it, from the first { to the last }.',
        extra: <Command text="cat ~/.codex-wrapt/auth.json" />,
      },
      {
        text: 'When Wrapt has it, delete this copy.',
        detail: 'The login works in one place only.',
        extra: <Command text="rm -r ~/.codex-wrapt" />,
      },
    ],
    note: 'Treat it like a password. Wrapt stores it encrypted.',
    done: 'Paste the login',
  },
};

export const keyGuide = (card: AiCard, vendor: KeyVendor): KeyGuide =>
  card === 'opencode' ? OPENCODE_GUIDE[vendor] : LOGIN_GUIDE[card];
