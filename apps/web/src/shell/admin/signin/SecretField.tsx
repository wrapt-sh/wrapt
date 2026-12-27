import { Button, Input, Pill } from '@wrapt/ui';

/**
 * The client secret of a provider, write-only (plan D6): the form never receives it. A provider
 * with a secret shows "Secret set" (from `has_secret`) and a button to type a new one; one from
 * the server environment cannot be replaced here.
 */
export function SecretField({
  id,
  hasSecret,
  fromEnvironment,
  replacing,
  value,
  onChange,
  onReplace,
}: {
  id: string;
  hasSecret: boolean;
  /** `credential_source` is `config`: the secret comes from the server environment. */
  fromEnvironment: boolean;
  /** The person asked to type a new secret. */
  replacing: boolean;
  value: string;
  onChange: (value: string) => void;
  onReplace: () => void;
}) {
  if (hasSecret && !replacing) {
    return (
      <div className="flex flex-wrap items-center gap-2.5 text-sm">
        <Pill variant="run">Secret set</Pill>
        <span className="text-fg-2">Stored encrypted. It is never shown again.</span>
        {fromEnvironment ? (
          <span className="text-fg-2">Comes from the server environment.</span>
        ) : (
          <Button size="sm" onClick={onReplace}>
            Replace secret
          </Button>
        )}
      </div>
    );
  }
  if (fromEnvironment) {
    return (
      <span className="text-sm text-fg-2">
        Not set in the server environment. Set the client secret there to turn this provider on.
      </span>
    );
  }
  return (
    <>
      <Input
        id={id}
        type="password"
        className="font-mono"
        autoComplete="new-password"
        spellCheck={false}
        placeholder={hasSecret ? 'New secret' : 'Client secret'}
        value={value}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      />
      <span className="text-sm text-fg-2">Stored encrypted. It is never shown again.</span>
    </>
  );
}
