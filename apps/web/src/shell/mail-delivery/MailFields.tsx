import { Button, Icon, Input, Pill, SegmentedControl } from '@wrapt/ui';
import { Lock } from 'lucide-react';
import { useState, type ReactNode, type SubmitEvent } from 'react';
import { AuthCode, AuthError, AuthField, AuthNote } from '@/shell/onboarding/public/AuthCard';
import type { MailPatchFields, MailStatus, MailTestResult, MailTransport } from './api';
import { MAIL_COPY, TEST_FAILURE } from './copy';
import { buildPatch, draftFrom, isDirty, localProblem, type MailDraft, type Tls } from './draft';

const HINT = 'text-[12px] text-fg-2';
const FINE = 'm-0 text-[12.5px] text-fg-2';

const TRANSPORT_OPTIONS: readonly { value: MailTransport; label: string }[] = [
  { value: 'off', label: 'Off' },
  { value: 'smtp', label: 'SMTP' },
  { value: 'ses', label: 'Amazon SES' },
];
const TLS_LABEL: Readonly<Record<Tls, string>> = {
  none: 'None',
  starttls: 'STARTTLS',
  tls: 'TLS',
};

export interface MailFieldsProps {
  status: MailStatus;
  /** Prefix of the field ids. */
  idPrefix: string;
  saving: boolean;
  testing: boolean;
  /** The last test message answer, or null. */
  testResult: MailTestResult | null;
  /** Why the save or the test could not run (a message, never a provider text). */
  error: string | null;
  /** The settings were saved and nothing has changed since. */
  saved: boolean;
  onSave: (fields: MailPatchFields) => void;
  onTest: () => void;
}

const present = (value: string | null | undefined): value is string =>
  value !== null && value !== undefined && value !== '';

function Kv({ rows }: { rows: readonly (readonly [string, ReactNode])[] }) {
  return (
    <dl className="m-0 grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1.5 rounded-lg border border-line px-3 py-2.5 text-[13px]">
      {rows.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-fg-2">{label}</dt>
          <dd className="m-0 min-w-0 [overflow-wrap:anywhere]">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** The mail settings as the server configuration holds them: read-only, no field to edit. */
function ConfigSummary({ status }: { status: MailStatus }) {
  const config = status.config;
  const ses = status.transport === 'ses';
  const rows: (readonly [string, ReactNode])[] = [['Transport', ses ? 'Amazon SES' : 'SMTP']];
  if (ses) {
    rows.push([
      'Region',
      <span key="r" className="font-mono">
        {config?.region ?? status.ses.region}
      </span>,
    ]);
    const role = config?.role_arn ?? status.ses.role_arn;
    if (present(role))
      rows.push([
        'Role ARN',
        <span key="a" className="font-mono">
          {role}
        </span>,
      ]);
  } else {
    const host = config?.host ?? status.smtp.host;
    const port = config?.port ?? status.smtp.port;
    rows.push(['Server', <span key="s" className="font-mono">{`${host}:${String(port)}`}</span>]);
    const tls = config?.tls ?? status.smtp.tls;
    rows.push([
      'Encryption',
      tls === 'starttls' || tls === 'tls' || tls === 'none' ? TLS_LABEL[tls] : tls,
    ]);
    const username = config?.username ?? status.smtp.username;
    if (present(username))
      rows.push([
        'Username',
        <span key="u" className="font-mono">
          {username}
        </span>,
      ]);
    if (status.smtp.password_set) {
      rows.push([
        'Password',
        <span key="p" className="text-fg-2">
          Set in the server configuration
        </span>,
      ]);
    }
  }
  const from = config?.from ?? status.from_address;
  if (present(from))
    rows.push([
      'From',
      <span key="f" className="font-mono">
        {from}
      </span>,
    ]);
  return (
    <>
      <AuthNote>
        <span className="flex items-start gap-2">
          <Icon icon={Lock} size={14} className="mt-px flex-none" />
          <span>
            <b>{MAIL_COPY.configTitle}</b> {MAIL_COPY.configBody}
          </span>
        </span>
      </AuthNote>
      <Kv rows={rows} />
    </>
  );
}

/**
 * The mail delivery fields (mockup `mdForm`): the transport, the non-secret settings, the SMTP
 * password as a write-only secret ("Saved" and Replace, never a value), Save and the test
 * message. The draft starts from the saved settings; the parent remounts this component (a new
 * `key`) when the settings are read again.
 */
export function MailFields({
  status,
  idPrefix,
  saving,
  testing,
  testResult,
  error,
  saved,
  onSave,
  onTest,
}: MailFieldsProps) {
  const [draft, setDraft] = useState<MailDraft>(() => draftFrom(status));
  const [problem, setProblem] = useState<string | null>(null);
  const set = (change: Partial<MailDraft>) => {
    setDraft((current) => ({ ...current, ...change }));
    setProblem(null);
  };

  const fromConfig = status.source === 'config';
  const dirty = !fromConfig && isDirty(status, draft);

  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    const message = localProblem(draft);
    if (message !== null) {
      setProblem(message);
      return;
    }
    onSave(buildPatch(draft));
  };

  const id = (name: string) => `${idPrefix}-mail-${name}`;
  const text = (
    name: string,
    label: string,
    value: string,
    change: (v: string) => void,
    extra: { inputMode?: 'numeric'; className?: string } = {},
  ) => (
    <AuthField id={id(name)} label={label}>
      <Input
        id={id(name)}
        value={value}
        autoComplete="off"
        onChange={(event) => {
          change(event.target.value);
        }}
        {...extra}
      />
    </AuthField>
  );

  const vault = status.vault;
  const passwordSaved = status.smtp.password_set;
  const tlsOptions: { value: Tls; label: string }[] = [
    { value: 'starttls', label: TLS_LABEL.starttls },
    { value: 'tls', label: TLS_LABEL.tls },
    ...(draft.tls === 'none' ? [{ value: 'none' as const, label: TLS_LABEL.none }] : []),
  ];

  const showTest = status.source !== 'off';
  const testDisabled = testing || dirty || saving;

  return (
    <form
      data-form="mail-delivery"
      onSubmit={submit}
      noValidate
      className="flex max-w-[560px] flex-col gap-3.5"
    >
      {fromConfig ? <ConfigSummary status={status} /> : null}
      {!fromConfig && !vault.available ? (
        <>
          <AuthNote tone="warn" role="alert">
            {MAIL_COPY.noVaultNote}
          </AuthNote>
          <AuthCode>{`${vault.env_var}=<output of: ${MAIL_COPY.vaultKeyCommand}>`}</AuthCode>
        </>
      ) : null}
      {fromConfig ? null : (
        <>
          <div className="flex flex-col gap-[5px]">
            <span className="text-sm font-medium text-fg-2">Send mail with</span>
            <div>
              <SegmentedControl<MailTransport>
                label="Send mail with"
                options={TRANSPORT_OPTIONS}
                value={draft.transport}
                onValueChange={(transport) => {
                  set({ transport });
                }}
              />
            </div>
          </div>
          {draft.transport === 'off' ? <p className={FINE}>{MAIL_COPY.offNote}</p> : null}
          {draft.transport === 'smtp' ? (
            <>
              <div className="grid grid-cols-1 gap-3 md:grid-cols-[minmax(0,1fr)_110px]">
                {text('host', 'SMTP host', draft.host, (host) => {
                  set({ host });
                })}
                {text(
                  'port',
                  'Port',
                  draft.port,
                  (port) => {
                    set({ port });
                  },
                  { inputMode: 'numeric' },
                )}
              </div>
              <div className="flex flex-col gap-[5px]">
                <span className="text-sm font-medium text-fg-2">Encryption</span>
                <div>
                  <SegmentedControl<Tls>
                    label="Encryption"
                    options={tlsOptions}
                    value={draft.tls}
                    onValueChange={(tls) => {
                      set({ tls });
                    }}
                  />
                </div>
                <span className={HINT}>
                  STARTTLS usually goes with port 587, TLS with port 465.
                </span>
              </div>
              {text('username', 'Username', draft.username, (username) => {
                set({ username });
              })}
              {vault.available ? (
                passwordSaved && draft.removePassword ? (
                  <div className="flex flex-col gap-[5px]">
                    <span className="text-sm font-medium text-fg-2">Password</span>
                    <div className="flex flex-wrap items-center gap-3 rounded-lg border border-line px-3 py-2.5">
                      <span className="min-w-40 flex-1 text-[13px]">
                        {MAIL_COPY.passwordRemoved}
                      </span>
                      <Button
                        type="button"
                        size="sm"
                        onClick={() => {
                          set({ removePassword: false });
                        }}
                      >
                        Undo
                      </Button>
                    </div>
                  </div>
                ) : passwordSaved && !draft.replacing ? (
                  <div className="flex flex-col gap-[5px]">
                    <span className="text-sm font-medium text-fg-2">Password</span>
                    <div className="flex flex-wrap items-center gap-3 rounded-lg border border-line px-3 py-2.5">
                      <div className="flex min-w-40 flex-1 flex-col gap-0.5 text-[13px]">
                        <b className="flex items-center gap-1.5 font-medium">
                          <Icon icon={Lock} size={13} />
                          {MAIL_COPY.savedPassword}
                        </b>
                        <span className={HINT}>{MAIL_COPY.passwordHint}</span>
                      </div>
                      <Pill variant="run">Saved</Pill>
                      <Button
                        type="button"
                        size="sm"
                        onClick={() => {
                          set({ replacing: true });
                        }}
                      >
                        Replace
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        onClick={() => {
                          set({ removePassword: true });
                        }}
                      >
                        Remove saved password
                      </Button>
                    </div>
                  </div>
                ) : (
                  <AuthField id={id('password')} label="Password">
                    <div className="flex gap-2">
                      <Input
                        id={id('password')}
                        type="password"
                        value={draft.password}
                        autoComplete="new-password"
                        placeholder="Not shown again after saving"
                        onChange={(event) => {
                          set({ password: event.target.value });
                        }}
                      />
                      {passwordSaved ? (
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          onClick={() => {
                            set({ replacing: false, password: '' });
                          }}
                        >
                          Cancel
                        </Button>
                      ) : null}
                    </div>
                    <span className={HINT}>{MAIL_COPY.passwordHint}</span>
                  </AuthField>
                )
              ) : null}
              {text('from', 'From address', draft.fromAddress, (fromAddress) => {
                set({ fromAddress });
              })}
              {text('from-name', 'From name', draft.fromName, (fromName) => {
                set({ fromName });
              })}
            </>
          ) : null}
          {draft.transport === 'ses' ? (
            <>
              {text(
                'region',
                'Region',
                draft.region,
                (region) => {
                  set({ region });
                },
                { className: 'font-mono' },
              )}
              <span className={HINT}>The AWS region your verified sender lives in.</span>
              {text('from', 'From address', draft.fromAddress, (fromAddress) => {
                set({ fromAddress });
              })}
              <span className={HINT}>It must be a verified identity in Amazon SES.</span>
              {text('from-name', 'From name', draft.fromName, (fromName) => {
                set({ fromName });
              })}
              {text(
                'role',
                'Role ARN to assume (optional)',
                draft.roleArn,
                (roleArn) => {
                  set({ roleArn });
                },
                { className: 'font-mono' },
              )}
              <span className={HINT}>
                Leave empty to use the server’s own AWS credentials. Amazon SES needs no password or
                key stored here.
              </span>
              <p className={FINE}>{MAIL_COPY.sesNote}</p>
            </>
          ) : null}
        </>
      )}
      {showTest ? (
        <div className="flex flex-col gap-2">
          <div className="flex flex-wrap items-center gap-2.5">
            <Button
              type="button"
              disabled={testDisabled}
              onClick={() => {
                onTest();
              }}
            >
              Send me a test message
            </Button>
            {testResult?.ok === true ? <Pill variant="run">Sent</Pill> : null}
            {testResult?.ok === false ? <Pill variant="idle">Failed</Pill> : null}
          </div>
          {dirty ? <span className={HINT}>{MAIL_COPY.testFirst}</span> : null}
          {testResult?.ok === true ? (
            <p role="status" className={FINE}>
              {MAIL_COPY.testSent}
            </p>
          ) : null}
          {testResult?.ok === false ? (
            <p role="alert" className={FINE}>
              {TEST_FAILURE[testResult.code ?? 'unknown']}
            </p>
          ) : null}
        </div>
      ) : null}
      {problem === null ? null : <AuthError>{problem}</AuthError>}
      {error === null ? null : <AuthError>{error}</AuthError>}
      {fromConfig ? null : (
        <div className="mt-4 flex flex-wrap items-center gap-2">
          <span className={HINT}>{saved && !dirty ? 'Saved.' : MAIL_COPY.confirmNote}</span>
          <span className="grow" />
          <Button type="submit" variant="primary" disabled={!dirty || saving}>
            Save
          </Button>
        </div>
      )}
    </form>
  );
}
