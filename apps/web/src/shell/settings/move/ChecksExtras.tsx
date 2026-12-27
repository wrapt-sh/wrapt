import type { MoveChecks } from './api';
import { Mono } from './parts';
import { Fine, Note, Panel } from './ui';

const DIRECTION: Readonly<Partial<Record<string, string>>> = {
  runner_dials: 'The runner dials in',
  wrapt_dials: 'This server dials the runner',
};

/**
 * "Runners" in the checks when the new server does not accept runner connections yet: the
 * paired runners, for information (the move is never blocked by it).
 */
export function RunnersCard({ runners }: { runners: NonNullable<MoveChecks['runners']> }) {
  if (runners.follow) return null;
  return (
    <Panel title="Runners" hint="For information; it does not block the move">
      <Note tone="warn">
        <b>Runners cannot follow:</b> the new server does not accept runner connections yet.
      </Note>
      {runners.runners.length === 0 ? null : (
        <ul className="m-0 flex list-none flex-col gap-2 p-0 text-[13px]">
          {runners.runners.map((runner) => (
            <li key={runner.name} className="flex flex-col gap-0.5">
              <b className="font-mono font-medium">{runner.name}</b>
              {DIRECTION[runner.direction] === undefined ? null : (
                <span className="text-fg-2">{DIRECTION[runner.direction]}</span>
              )}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

/**
 * For a move to a computer: what stops working there (plugins that need a public address) and
 * the runners that cannot follow. Information only (mockup `mvsToComputerPanels`).
 */
export function ToComputerPanels({
  toComputer,
}: {
  toComputer: NonNullable<MoveChecks['to_computer']>;
}) {
  return (
    <>
      {toComputer.plugins_need_public_address.length === 0 ? null : (
        <Panel
          title="Stops working on a computer"
          hint="For information; it does not block the move"
        >
          <ul className="m-0 flex list-none flex-col gap-1.5 p-0 text-[13px]">
            {toComputer.plugins_need_public_address.map((plugin) => (
              <li key={plugin.plugin}>
                <b className="font-medium">{plugin.name}</b>
              </li>
            ))}
          </ul>
          <Fine>These need a public address. They work again if Wrapt moves back to a server.</Fine>
        </Panel>
      )}
      {toComputer.runners_cannot_follow.length === 0 ? null : (
        <Panel title="Runners that cannot follow">
          <ul className="m-0 flex list-none flex-col gap-2 p-0 text-[13px]">
            {toComputer.runners_cannot_follow.map((runner) => (
              <li key={runner.name} className="flex flex-col gap-0.5">
                <Mono>{runner.name}</Mono>
                <span className="text-fg-2">
                  This computer cannot reach it. Pair it again after the move; a relay comes later.
                </span>
              </li>
            ))}
          </ul>
        </Panel>
      )}
    </>
  );
}
