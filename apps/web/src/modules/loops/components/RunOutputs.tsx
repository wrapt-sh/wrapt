import { Button, Markdown, Pill } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Fragment, useState } from 'react';
import { EntityChip } from '@/shell/sdk';
import { useRefTitles } from '../hooks/useRefTitles';
import { outputKindLabel } from '../format';
import { confidenceText } from '../review-model';
import { outputStateLabel } from '../run-model';
import type { Output } from '../types';

const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3';
const TD = 'border-b border-line px-2.5 py-2 align-middle group-last/o:border-b-0';

/** A test run's would-be result: `{title, markdown}` for a note, as the engine records it. */
function previewParts(preview: unknown): { title: string | undefined; body: string | undefined } {
  const p = (typeof preview === 'object' && preview !== null ? preview : {}) as Record<
    string,
    unknown
  >;
  return {
    title: typeof p['title'] === 'string' ? p['title'] : undefined,
    body: typeof p['markdown'] === 'string' ? p['markdown'] : undefined,
  };
}

function Preview({ preview }: { preview: unknown }) {
  const { title, body } = previewParts(preview);
  return (
    <section
      aria-label="Preview"
      className="flex flex-col gap-1.5 rounded-md border border-line-2 bg-sunken px-3 py-2.5 text-left"
    >
      {title ? <b className="text-md font-semibold">{title}</b> : null}
      {body ? (
        <Markdown
          markdown={body}
          className="max-w-[68ch] text-[13px] leading-[1.6]"
          renderRef={(ref, label) => <EntityChip refId={ref} title={label} />}
        />
      ) : null}
      {!title && !body ? (
        <pre className="text-xs whitespace-pre-wrap">{JSON.stringify(preview, null, 2)}</pre>
      ) : null}
    </section>
  );
}

/**
 * The outputs of a run (D12): kind, target, state, confidence and the proposal that holds it. An
 * output with a `preview` (a test run's would-be note or task, which has no target and no
 * proposal) opens its title and Markdown body. The server sends a preview only to the owner of the
 * run's content, and the body goes through the sanitising Markdown view, never as HTML.
 */
export function RunOutputs({ outputs }: { outputs: readonly Output[] }) {
  const titles = useRefTitles(outputs.flatMap((o) => (o.target_ref ? [o.target_ref] : [])));
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const toggle = (id: string): void => {
    setOpen((set) => {
      const next = new Set(set);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };
  return (
    <div className="overflow-x-auto rounded-lg border border-line bg-surface">
      <table aria-label="Outputs" className="w-full border-collapse text-[12.5px]">
        <thead>
          <tr>
            <th className={TH}>Kind</th>
            <th className={TH}>Target</th>
            <th className={TH}>State</th>
            <th className={`${TH} text-right`}>Confidence</th>
            <th className={TH}>Proposal</th>
          </tr>
        </thead>
        <tbody>
          {outputs.map((output) => {
            const hasPreview = output.preview !== null && output.preview !== undefined;
            const expanded = open.has(output.id);
            return (
              <Fragment key={output.id}>
                <tr className="group/o">
                  <td className={TD}>{outputKindLabel(output.kind)}</td>
                  <td className={TD}>
                    <span className="inline-flex flex-wrap items-center gap-2">
                      {output.target_ref ? (
                        <EntityChip
                          refId={output.target_ref}
                          title={titles.get(output.target_ref)}
                        />
                      ) : null}
                      {hasPreview ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          aria-expanded={expanded}
                          onClick={() => {
                            toggle(output.id);
                          }}
                        >
                          {expanded ? 'Hide preview' : 'Show preview'}
                        </Button>
                      ) : null}
                      {!output.target_ref && !hasPreview ? '–' : null}
                    </span>
                  </td>
                  <td className={TD}>
                    <Pill variant={output.state === 'pending' ? 'accent' : 'neutral'}>
                      {outputStateLabel(output.state)}
                    </Pill>
                  </td>
                  <td className={`${TD} text-right tabular-nums`}>
                    {confidenceText(output.confidence)}
                  </td>
                  <td className={TD}>
                    {output.proposal_ref ? (
                      <Link
                        to="/inbox/$tab"
                        params={{ tab: 'review' }}
                        search={{ item: output.proposal_ref } as never}
                        className="inline-flex h-5.5 items-center rounded-md border border-line-2 bg-surface px-1.75 text-sm leading-none text-fg hover:bg-hover"
                      >
                        {output.proposal_ref}
                      </Link>
                    ) : (
                      '–'
                    )}
                  </td>
                </tr>
                {hasPreview && expanded ? (
                  <tr>
                    <td colSpan={5} className="border-b border-line px-2.5 py-2">
                      <Preview preview={output.preview} />
                    </td>
                  </tr>
                ) : null}
              </Fragment>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
