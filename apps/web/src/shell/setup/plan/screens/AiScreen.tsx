import type { Agent } from '@wrapt/ui';
import { useRef, useState, type ReactNode } from 'react';
import { Options } from '../../look/choices';
import { AgentIcon, IconBox, Info, Head, Label, Line, Pill, Problem, Soft } from '../../look/parts';
import { Nav } from '../../look/Shell';
import { readPaste, type AiCard } from '../credentials';
import type { CredentialAccount, Payer, SetupSecrets, Use } from '../plan';
import { PAYER_ACCEPT, PAYER_NAME } from '../words';
import { KeysDialog } from './KeysDialog';
import type { ScreenNav } from './types';

interface CardCopy {
  card: AiCard;
  name: string;
  agent: Agent;
  accounts: readonly CredentialAccount[];
  help: React.ReactNode;
  /** The pill of an empty card. */
  none: string;
  /** What the field takes, for a screen reader. */
  field: string;
  placeholder: string;
  how: string;
}

const CARDS: readonly CardCopy[] = [
  {
    card: 'claude',
    name: 'Claude Code',
    agent: 'claude',
    accounts: ['claude'],
    help: (
      <>
        Paste what <span className="mono">claude setup-token</span> prints
      </>
    ),
    none: 'Not added',
    field: 'Claude Code login',
    placeholder: 'Paste it here',
    how: 'How to get the token',
  },
  {
    card: 'codex',
    name: 'Codex',
    agent: 'codex',
    accounts: ['codex'],
    help: 'Paste a login made just for Wrapt',
    none: 'Not added',
    field: 'Codex login',
    placeholder: 'Paste it here',
    how: 'How to get the login',
  },
  {
    card: 'opencode',
    name: 'OpenCode',
    agent: 'opencode',
    accounts: ['opencode-anthropic', 'opencode-openai'],
    help: 'An Anthropic or OpenAI key, billed per use',
    none: 'API key',
    field: 'Anthropic or OpenAI API key',
    placeholder: 'Paste a key',
    how: 'How to get a key',
  },
];

const CHECKED_LATER = 'Checked when Wrapt is set up';
const ADDED: Record<CredentialAccount, string> = {
  claude: CHECKED_LATER,
  codex: CHECKED_LATER,
  'opencode-anthropic': `Anthropic API key. ${CHECKED_LATER}`,
  'opencode-openai': `OpenAI API key. ${CHECKED_LATER}`,
};

interface AiCardProps {
  copy: CardCopy;
  credentials: SetupSecrets['credentials'];
  connected: readonly CredentialAccount[];
  input: (element: HTMLInputElement | null) => void;
  onAdd: (account: CredentialAccount, secret: string) => void;
  onReplace: () => void;
  onHow: () => void;
  /** More lines under the text: what the tool has that Wrapt cannot use. */
  notes?: ReactNode;
}

function AccountCard({
  copy,
  credentials,
  connected,
  input,
  onAdd,
  onReplace,
  onHow,
  notes,
}: AiCardProps) {
  const [text, setText] = useState('');
  const [problem, setProblem] = useState<string | null>(null);
  const added = copy.accounts.find((account) => (credentials[account] ?? '') !== '');
  const works = copy.accounts.some((account) => connected.includes(account));
  const errorId = `setup-${copy.card}-error`;
  const add = () => {
    const read = readPaste(copy.card, text);
    if ('problem' in read) {
      setProblem(read.problem);
      return;
    }
    setText('');
    setProblem(null);
    onAdd(read.account, read.secret);
  };
  return (
    <div className="ob3-card" role="group" aria-label={copy.name}>
      <AgentIcon agent={copy.agent} label={copy.name} />
      <span className="ob3-ct">{copy.name}</span>
      {works ? (
        <Pill tone="good">Connected</Pill>
      ) : added === undefined ? (
        <Pill>{copy.none}</Pill>
      ) : (
        <Pill tone="good">Added</Pill>
      )}
      <span className="ob3-cd">
        {works ? 'Works on this Wrapt' : added === undefined ? copy.help : ADDED[added]}
      </span>
      {notes}
      {works ? null : (
        <div className="ob3-pastes">
          {added === undefined ? (
            <>
              <div className="ob3-paste">
                {/* A password field: a login is never shown on the screen. */}
                <input
                  ref={input}
                  type="password"
                  className="input mono"
                  aria-label={copy.field}
                  placeholder={copy.placeholder}
                  autoComplete="off"
                  spellCheck={false}
                  value={text}
                  {...(problem === null
                    ? {}
                    : { 'aria-invalid': true, 'aria-describedby': errorId })}
                  onChange={(event) => {
                    setText(event.target.value);
                    setProblem(null);
                  }}
                  onKeyDown={(event) => {
                    if (event.key !== 'Enter') return;
                    event.preventDefault();
                    add();
                  }}
                />
                <Soft strong aria-label={`Add ${copy.name}`} onClick={add}>
                  Add
                </Soft>
              </div>
              {problem === null ? null : <Problem id={errorId}>{problem}</Problem>}
              <Soft onClick={onHow}>{copy.how}</Soft>
            </>
          ) : (
            <Soft aria-label={`Replace ${copy.name}`} onClick={onReplace}>
              Replace
            </Soft>
          )}
        </div>
      )}
    </div>
  );
}

/** An AI tool as the desktop app finds it on this computer (ADR-0130 section 9). */
export interface AppTool {
  card: AiCard;
  found: boolean;
  version: string | null;
  /** The models a model server on this computer runs for it: they need no login (OS5d-1). */
  localModels: readonly string[];
  state: 'idle' | 'connecting' | 'connected' | 'failed';
  /** What Connect gave Wrapt: "your Anthropic API key". */
  imported: readonly string[];
  /** What the tool holds and Connect did not take. */
  notImported: readonly { name: string; reason: string }[];
  /** Why the last Connect failed; `noKey` when the tool stores no key that Wrapt can use. */
  problem: { message: string; detail: string | null; noKey: boolean } | null;
}

/** The app's way to connect: the tool's own sign-in, with nothing to paste. */
export interface AppTools {
  /** "this Mac". */
  here: string;
  /** `null` while the app still looks for them, and when it could not. */
  tools: readonly AppTool[] | null;
  /** Why the app could not look for them. */
  failed?: string | null;
  onLook?: () => void;
  onConnect: (card: AiCard) => void;
  onCancel: () => void;
}

/** "Anthropic API key and OpenAI API key", from the app's "your Anthropic API key". */
const keyNames = (names: readonly string[]): string =>
  names.map((name) => name.replace(/^your /, '')).join(' and ');

/** "3 models on this Mac, no key needed". */
const modelsHere = ({ localModels }: AppTool, here: string): string =>
  `${String(localModels.length)} ${localModels.length === 1 ? 'model' : 'models'} on ${here}, no key needed`;

/** What the tool holds and Wrapt did not take, with the reason. */
const notCopied = (tool: AppTool): ReactNode =>
  tool.notImported.map(({ name, reason }) => (
    <span key={name} className="ob3-cd">
      Not copied: {`${name}, ${reason}`}
    </span>
  ));

function ToolCard({
  copy,
  tool,
  app,
  waits,
}: {
  copy: CardCopy;
  tool: AppTool;
  app: AppTools;
  /** Another tool is connecting: one at a time. */
  waits: boolean;
}) {
  // OpenCode has no sign-in for Wrapt: Connect copies the API keys it stores.
  const copies = copy.card === 'opencode';
  const { state, problem } = tool;
  // OpenCode with models on this computer is ready as it is; copying its keys adds to them.
  const ready = tool.localModels.length > 0;
  const version = tool.version === null ? '' : `Version ${tool.version}. `;
  const [pill, text] =
    state === 'connected'
      ? [
          <Pill tone="good">Connected</Pill>,
          copies ? `${keyNames(tool.imported)} copied, billed per use` : 'Wrapt has its own login',
        ]
      : state === 'connecting'
        ? [
            <Pill tone="warn">{copies ? 'Connecting' : 'Waiting for you'}</Pill>,
            copies
              ? 'Reading the keys OpenCode has stored'
              : `Approve ${copy.name} in your browser`,
          ]
        : state === 'failed'
          ? [
              ready ? <Pill tone="good">Connected</Pill> : <Pill tone="bad">Not connected</Pill>,
              problem?.message ?? '',
            ]
          : ready
            ? [<Pill tone="good">Connected</Pill>, null]
            : tool.found
              ? [
                  <Pill>Found on {app.here}</Pill>,
                  `${version}${copies ? 'Copies the API keys OpenCode has' : 'Signs in through your browser'}`,
                ]
              : [<Pill>Not on {app.here}</Pill>, 'Install it, or add it later in Settings'];
  return (
    <div className="ob3-card" role="group" aria-label={copy.name}>
      <AgentIcon agent={copy.agent} label={copy.name} />
      <span className="ob3-ct">{copy.name}</span>
      {pill}
      {ready ? <span className="ob3-cd">{modelsHere(tool, app.here)}</span> : null}
      {text === null ? null : (
        <span className="ob3-cd" {...(state === 'failed' ? { role: 'alert' } : {})}>
          {text}
        </span>
      )}
      {state !== 'failed' || problem === null || problem.detail === null ? null : (
        <span className="ob3-cd mono">{problem.detail}</span>
      )}
      {state === 'connected' || state === 'failed' ? notCopied(tool) : null}
      {state === 'connected' ||
      (state === 'idle' && !tool.found) ||
      (ready && problem?.noKey === true) ? null : (
        <div className="ob3-pastes">
          {state === 'connecting' ? (
            <Soft aria-label={`Cancel ${copy.name}`} onClick={app.onCancel}>
              Cancel
            </Soft>
          ) : (
            <Soft
              strong={state === 'idle' && !ready}
              disabled={waits}
              aria-label={
                state !== 'idle'
                  ? `Try ${copy.name} again`
                  : ready
                    ? `Copy API keys from ${copy.name}`
                    : `Connect ${copy.name}`
              }
              onClick={() => {
                app.onConnect(copy.card);
              }}
            >
              {state !== 'idle' ? 'Try again' : ready ? 'Copy its API keys' : 'Connect'}
            </Soft>
          )}
        </div>
      )}
    </div>
  );
}

/** What the paste card says in the app, where OpenCode gave nothing to copy. */
const pasteInstead = (copy: CardCopy, tool: AppTool, here: string): CardCopy =>
  tool.problem?.noKey === true
    ? {
        ...copy,
        none: 'No key stored',
        help: `OpenCode has no Anthropic or OpenAI key, and found no model on ${here}`,
      }
    : copy;

/** Wrapt on the person's own computer finds OpenCode's local models there by itself (OS5d-1). */
const KEY_OR_LOCAL = 'An Anthropic or OpenAI key, billed per use. Models in Ollama need none';

/** OpenCode's keys are pasted when it is not here, or holds none and has no model of its own. */
const pastes = (tool: AppTool): boolean =>
  tool.card === 'opencode' &&
  tool.state !== 'connected' &&
  tool.localModels.length === 0 &&
  (!tool.found || tool.problem?.noKey === true);

export interface AiScreenProps extends ScreenNav {
  use: Use;
  /** The desktop app: the tools on this computer, connected through their own sign-in. */
  app?: AppTools | undefined;
  /** Something stopped the setup from starting. */
  problem?: string | null;
  /** What was pasted in this tab, in memory. */
  credentials: SetupSecrets['credentials'];
  onCredentials: (credentials: SetupSecrets['credentials']) => void;
  /** Accounts that already work on this Wrapt (a setup that was interrupted). */
  connected?: readonly CredentialAccount[];
  /** The company already has an account of its own. */
  companyAccount?: boolean;
  /** The page was reloaded after a login was pasted. */
  lost?: boolean;
  payer: Payer | null;
  onPayer: (payer: Payer) => void;
  accepted: boolean;
  onAccept: (accepted: boolean) => void;
}

/** "Connect your AI accounts", and for a team who pays for them (plan D7). */
export function AiScreen({
  use,
  app,
  problem = null,
  credentials,
  onCredentials,
  connected = [],
  companyAccount = false,
  lost = false,
  payer,
  onPayer,
  accepted,
  onAccept,
  onBack,
  onNext,
  dots,
}: AiScreenProps) {
  const [how, setHow] = useState<AiCard | null>(null);
  const inputs = useRef(new Map<AiCard, HTMLInputElement>());
  const team = use === 'team';
  const pasted = Object.values(credentials).some((secret) => secret !== '');
  const none =
    !pasted &&
    connected.length === 0 &&
    app?.tools?.some((tool) => tool.state === 'connected') !== true;
  const localModels = app?.tools?.some((tool) => tool.localModels.length > 0) === true;
  const connecting = app?.tools?.find((tool) => tool.state === 'connecting');
  const failed = app?.failed ?? null;
  const wait = !team
    ? null
    : payer === null
      ? 'Choose who pays to continue.'
      : payer === 'pooled_seats' && !accepted
        ? 'Tick the box to choose pooled seats.'
        : null;
  const without = (copy: CardCopy) =>
    Object.fromEntries(
      Object.entries(credentials).filter(
        ([account]) => !copy.accounts.includes(account as CredentialAccount),
      ),
    ) as SetupSecrets['credentials'];
  return (
    <>
      <Head dense={team} title="Connect your AI accounts">
        {app === undefined
          ? 'Threads run Claude Code, Codex or OpenCode. Paste a login or a key.'
          : 'Threads run Claude Code, Codex or OpenCode. Connect at least one.'}
      </Head>
      <div className="ob3-panel">
        {app?.tools !== null ? null : failed === null ? (
          <p role="status" className="ob3-note">
            Looking for them on {app.here}…
          </p>
        ) : (
          <div className="ob3-do">
            <p className="ob3-nowd" role="alert">
              {failed}
            </p>
            <div className="ob3-btns">
              <Soft strong onClick={app.onLook}>
                Try again
              </Soft>
            </div>
          </div>
        )}
        <div
          className="ob3-cards"
          hidden={app?.tools === null}
          style={{ '--n': CARDS.length } as React.CSSProperties}
        >
          {CARDS.map((copy) => {
            const tool = app?.tools?.find(({ card }) => card === copy.card);
            // The app takes a pasted key for OpenCode only: no field whose login it would lose.
            if (app !== undefined && tool === undefined) return null;
            return app !== undefined && tool !== undefined && !pastes(tool) ? (
              <ToolCard
                key={copy.card}
                copy={copy}
                tool={tool}
                app={app}
                waits={connecting !== undefined}
              />
            ) : (
              <AccountCard
                key={copy.card}
                copy={
                  tool === undefined
                    ? use === 'solo' && copy.card === 'opencode'
                      ? { ...copy, help: KEY_OR_LOCAL }
                      : copy
                    : pasteInstead(copy, tool, app?.here ?? 'this computer')
                }
                credentials={credentials}
                connected={connected}
                input={(element) => {
                  if (element === null) inputs.current.delete(copy.card);
                  else inputs.current.set(copy.card, element);
                }}
                onAdd={(account, secret) => {
                  onCredentials({ ...without(copy), [account]: secret });
                }}
                onReplace={() => {
                  onCredentials(without(copy));
                }}
                onHow={() => {
                  setHow(copy.card);
                }}
                notes={tool === undefined ? null : notCopied(tool)}
              />
            );
          })}
        </div>
        {team ? (
          <>
            <div className="ob3-sep" />
            <Label>
              Who pays for your team&apos;s AI accounts{' '}
              <Info label="About who pays">
                With <b>Company account</b>, the accounts above become the company&apos;s. With{' '}
                <b>Pooled seats</b> they stay yours; people add accounts to a shared pool later.
              </Info>
            </Label>
            <Options<Payer>
              two
              label="Who pays"
              value={payer}
              onChange={onPayer}
              options={[
                {
                  value: 'company_account',
                  title: PAYER_NAME.company_account,
                  line: 'Accounts the company owns',
                  icon: <IconBox name="key" />,
                },
                {
                  value: 'pooled_seats',
                  title: PAYER_NAME.pooled_seats,
                  line: 'People share their seats',
                  icon: <IconBox name="team" />,
                },
              ]}
            />
            {payer === 'pooled_seats' ? (
              <label className="ob3-checkline">
                <input
                  type="checkbox"
                  checked={accepted}
                  onChange={(event) => {
                    onAccept(event.target.checked);
                  }}
                />
                {PAYER_ACCEPT}
              </label>
            ) : payer === 'company_account' ? (
              <p className="ob3-nowd">
                {pasted
                  ? 'The accounts above belong to the company.'
                  : companyAccount
                    ? 'The company already has an account on this Wrapt.'
                    : "Add one of the company's accounts above. Invites wait until there is one."}
              </p>
            ) : null}
          </>
        ) : null}
      </div>
      <Line
        tone="faint"
        info={
          app === undefined
            ? 'Each login is stored encrypted on this Wrapt and never shown again. Signing in with your plan and API keys come later.'
            : "Connect runs the tool's own sign-in in your browser, for a login that belongs to Wrapt. Your own login is unchanged, and this app keeps no copy once Wrapt is set up. For OpenCode, Connect copies the API keys it has stored."
        }
      >
        {lost && !pasted
          ? 'The page was reloaded. Paste your logins again: Wrapt keeps no copy until setup.'
          : none
            ? localModels
              ? `Threads can run on the models on ${app.here}. You can add an account later.`
              : 'Threads need an AI account. You can add one later.'
            : app === undefined
              ? 'Wrapt checks them while it sets up.'
              : 'Wrapt gets its own login.'}
      </Line>
      {problem === null ? null : <Line tone="bad">{problem}</Line>}
      <Nav
        onBack={onBack}
        onNext={onNext}
        next={use === 'solo' ? 'Set up Wrapt' : 'Continue'}
        wait={wait}
        disabled={connecting !== undefined || (app?.tools === null && failed === null)}
        skip={none && use !== 'solo' && wait === null ? { onSkip: onNext } : null}
        dots={dots}
      />
      <KeysDialog
        card={how}
        onClose={() => {
          setHow(null);
        }}
        field={(card) => inputs.current.get(card) ?? null}
      />
    </>
  );
}
