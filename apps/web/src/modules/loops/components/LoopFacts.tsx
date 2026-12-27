import { policySentence, runsOn, toolName } from '../format';
import type { LoopClass, LoopDefinition } from '../types';

/**
 * The key-value block (mockup `.kv`, D7): what the loop writes (readable tool names), how its
 * results are handled and where it runs. What it reads is not listed (D13): it reads what its
 * owner can.
 */
export function LoopFacts({
  definition,
  loopClass,
}: {
  definition: LoopDefinition | undefined;
  loopClass: LoopClass | null | undefined;
}) {
  const writes = (definition?.writes ?? []).map(toolName);
  const cls = loopClass ?? definition?.class ?? undefined;
  return (
    <div role="group" aria-label="About this loop">
      <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px] max-[860px]:grid-cols-[110px_minmax(0,1fr)]">
        <dt className="text-fg-3">Writes</dt>
        <dd>
          {writes.length === 0 ? <span className="text-fg-3">Nothing</span> : writes.join(', ')}
        </dd>
        <dt className="text-fg-3">Results</dt>
        <dd>{policySentence(definition?.output ?? { policy: 'review' })}</dd>
        {cls ? (
          <>
            <dt className="text-fg-3">Runs on</dt>
            <dd>{runsOn(cls)}</dd>
          </>
        ) : null}
      </dl>
    </div>
  );
}
