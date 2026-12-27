import type { CredentialAccount } from './plan';

/** The card a login is pasted into. OpenCode's one field takes either API key. */
export type AiCard = 'claude' | 'codex' | 'opencode';

export type PasteReading = { account: CredentialAccount; secret: string } | { problem: string };

const EMPTY: Record<AiCard, string> = {
  claude: 'Paste the token first.',
  codex: 'Paste the login first.',
  opencode: 'Paste a key first.',
};
const WRONG_FORM: Record<AiCard, string> = {
  claude: 'Paste the whole token that claude setup-token prints.',
  codex: 'Paste the whole login, from the first { to the last }.',
  opencode: 'An Anthropic key starts with sk-ant-, an OpenAI key with sk-.',
};
const BAD_KEY = 'Paste the whole API key: 20 to 400 characters with no spaces.';

type Kind = 'claude-token' | 'codex-login' | 'anthropic-key' | 'openai-key';
const CARD_OF: Record<Kind, AiCard> = {
  'claude-token': 'claude',
  'codex-login': 'codex',
  'anthropic-key': 'opencode',
  'openai-key': 'opencode',
};
const OTHER_KIND: Record<Kind, string> = {
  'claude-token': 'This is a Claude Code token. Paste it under Claude Code.',
  'codex-login': 'This is a Codex login. Paste it under Codex.',
  'anthropic-key': 'This is an Anthropic API key. Paste it under OpenCode.',
  'openai-key': 'This is an OpenAI API key. Paste it under OpenCode.',
};

const field = (value: unknown, name: string): unknown =>
  typeof value === 'object' && value !== null
    ? (value as Record<string, unknown>)[name]
    : undefined;
const filled = (value: unknown): boolean => typeof value === 'string' && value.trim() !== '';

/** What a pasted JSON file is: the server reads the same fields (`pool/account.rs`). */
function kindOfFile(text: string): Kind | null {
  let file: unknown;
  try {
    file = JSON.parse(text);
  } catch {
    return null;
  }
  const claude = field(file, 'claudeAiOauth') ?? file;
  if (filled(field(claude, 'accessToken'))) return 'claude-token';
  if (filled(field(field(file, 'tokens'), 'access_token'))) return 'codex-login';
  return filled(field(file, 'OPENAI_API_KEY')) ? 'codex-login' : null;
}

function kindOf(text: string): Kind | null {
  if (text.startsWith('{')) return kindOfFile(text);
  if (text.startsWith('sk-ant-oat')) return 'claude-token';
  if (text.startsWith('sk-ant-')) return 'anthropic-key';
  return text.startsWith('sk-') ? 'openai-key' : null;
}

/**
 * Reads what was pasted into a card. Before setup there is no session to check a login with, so
 * this looks at its form only: which account it is, or one sentence that says what to do. The
 * sentence never repeats the paste. The server checks the login itself in "Setting up".
 */
export function readPaste(card: AiCard, text: string): PasteReading {
  const trimmed = text.trim();
  if (trimmed === '') return { problem: EMPTY[card] };
  // A terminal may break a long token over two lines; a JSON file keeps its own.
  const secret = trimmed.startsWith('{') ? trimmed : trimmed.replace(/\s+/g, '');
  const kind = kindOf(secret);
  if (kind === null) return { problem: WRONG_FORM[card] };
  if (CARD_OF[kind] !== card) return { problem: OTHER_KIND[kind] };
  if (kind === 'claude-token') return { account: 'claude', secret };
  if (kind === 'codex-login') return { account: 'codex', secret };
  // `check_api_key` on the server: 20 to 400 printable ASCII characters.
  if (!/^[\x21-\x7e]{20,400}$/.test(secret)) return { problem: BAD_KEY };
  return { account: kind === 'anthropic-key' ? 'opencode-anthropic' : 'opencode-openai', secret };
}
