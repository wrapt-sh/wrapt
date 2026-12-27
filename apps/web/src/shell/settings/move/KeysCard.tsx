import type { MoveChecks, MoveKey } from './api';
import { Panel, Tick } from './ui';

const STORE: Readonly<Partial<Record<string, string>>> = {
  ok: 'Readable',
  empty: 'Nothing stored',
  failed: 'Not readable',
};

/** Whether a key is fine: configured here, and every store it protects reads. */
export function keyOk(key: MoveKey): boolean {
  return key.configured && key.stores.every((s) => s.status !== 'failed');
}

function value(key: MoveKey): string {
  if (!key.configured && key.stores.length === 0) return 'Not configured';
  return key.stores
    .map((s) => `${s.name}: ${STORE[s.status] ?? s.status}${s.reason ? ` (${s.reason})` : ''}`)
    .join(' · ');
}

/** "Keys" (mockup `mvKeys`): the server needs each key to read what it receives. */
export function KeysCard({ keys }: { keys: MoveChecks['keys'] }) {
  return (
    <Panel title="Keys" hint="The server needs each key to read what it receives">
      <ul className="m-0 flex list-none flex-col gap-2 p-0">
        {keys.items.map((key) => (
          <li key={key.name} className="flex flex-wrap items-center gap-2.5 text-[13px]">
            <Tick ok={keyOk(key)} />
            <span>{key.name}</span>
            <span className="text-fg-2">{value(key)}</span>
          </li>
        ))}
      </ul>
    </Panel>
  );
}
