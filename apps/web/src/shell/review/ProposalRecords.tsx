import { MAIL_COPY } from '../mail/copy';
import type { Proposal } from './api';
import { OUTCOME_UNKNOWN } from './model';
import { ActorLabel, ProposalTime } from './Attribution';
import { rejectReasonLabels, stateLabels } from './labels';

export function ProposalRecords({ proposal: p }: { proposal: Proposal }) {
  return (
    <div className="space-y-4 text-sm text-fg-2">
      {p.decision && (
        <section aria-label="Decision record" className="space-y-1 border-t border-line pt-3">
          <h3 className="font-medium text-fg">Decision</h3>
          <p>
            <ActorLabel actor={p.decision.by} /> · <ProposalTime at={p.decision.at} />
          </p>
          {p.decision.reason_code && <p>{rejectReasonLabels[p.decision.reason_code]}</p>}
          {!p.redacted && p.decision.note && (
            <p className="whitespace-pre-wrap break-words">{p.decision.note}</p>
          )}
          {p.decision.edited && <p>Edited by reviewer</p>}
          {p.decision.rebased_from != null && <p>Rebased from version {p.decision.rebased_from}</p>}
        </section>
      )}
      {p.applied && (
        <section aria-label="Application record" className="space-y-1 border-t border-line pt-3">
          <h3 className="font-medium text-fg">Application</h3>
          <p>
            <ProposalTime at={p.applied.at} />
          </p>
          {p.applied.version != null && <p>Version {p.applied.version}</p>}
        </section>
      )}
      {p.error && (
        <section
          aria-label="Application error"
          className="space-y-1 rounded-md border border-line p-3"
        >
          <h3 className="font-medium text-fg">Application error</h3>
          <p className="font-mono">{p.error.code}</p>
          {p.redacted || !p.error.message ? (
            <p>The error message is hidden because it may include data you can't access.</p>
          ) : (
            <p className="whitespace-pre-wrap break-words">{p.error.message}</p>
          )}
          {!__WRAPT_CORE__ && p.error.code === OUTCOME_UNKNOWN && (
            <p className="font-medium text-fg">{MAIL_COPY.unknownOutcome}</p>
          )}
        </section>
      )}
      {!!p.transitions?.length && (
        <details className="border-t border-line pt-3">
          <summary className="cursor-pointer font-medium text-fg">History</summary>
          <ol className="mt-2 space-y-3">
            {p.transitions.map((t) => (
              <li key={t.seq} className="space-y-1 border-l-2 border-line-2 pl-3">
                <p>
                  {stateLabels[t.from]} → {stateLabels[t.to]}
                </p>
                <p>
                  <ActorLabel actor={t.actor} /> · <ProposalTime at={t.at} />
                </p>
                {!p.redacted && t.note && (
                  <p className="whitespace-pre-wrap break-words">{t.note}</p>
                )}
              </li>
            ))}
          </ol>
        </details>
      )}
    </div>
  );
}
