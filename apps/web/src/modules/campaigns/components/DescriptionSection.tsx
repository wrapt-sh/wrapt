import { toApiError } from '@wrapt/api-client/query';
import { RichTextEditor } from '@wrapt/editor';
import { Button, Icon, Markdown } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Pencil } from 'lucide-react';
import { Suspense, useRef, useState } from 'react';
import { EntityChip, notify, useEditorServices } from '@/shell/sdk';
import { patchCampaign } from '../api';
import { descriptionMarkdown, toDescription } from '../page-model';
import type { Campaign } from '../types';
import { actionErrorText } from './action-error';

/**
 * The description (mockup "Description" section) in `@wrapt/editor` (preset `description`,
 * Markdown), saved with PATCH `{ description: { markdown } }` and the campaign's version as
 * `If-Match`. Reading is the rendered Markdown; Edit opens the editor. Mod-Enter or Save saves,
 * Escape or Cancel leaves.
 */
export function DescriptionSection({
  campaign,
  editable,
}: {
  campaign: Campaign;
  editable: boolean;
}) {
  const services = useEditorServices();
  const saved = descriptionMarkdown(campaign.description);
  const [draft, setDraft] = useState<string | undefined>();
  const latest = useRef('');
  const box = useRef<HTMLDivElement>(null);
  const [problem, setProblem] = useState<string>();
  const save = useMutation({
    mutationFn: (markdown: string) =>
      patchCampaign(campaign.key, { description: toDescription(markdown) }, campaign.version),
    onSuccess: () => {
      setDraft(undefined);
    },
    onError: (error) => {
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      setProblem(actionErrorText(error));
    },
  });
  const edit = (): void => {
    setProblem(undefined);
    latest.current = saved;
    setDraft(saved);
  };
  const submit = (markdown: string): void => {
    if (save.isPending) return;
    setProblem(undefined);
    save.mutate(markdown);
  };
  return (
    <section aria-labelledby="cp-description-heading" className="flex flex-col gap-2.5">
      <div className="flex items-center gap-2">
        <h3 id="cp-description-heading" className="text-[13px] font-semibold">
          Description
        </h3>
        <span className="flex-1" />
        {editable && draft === undefined ? (
          <Button size="sm" variant="ghost" onClick={edit}>
            <Icon icon={Pencil} size={14} />
            Edit description
          </Button>
        ) : null}
      </div>
      {draft !== undefined ? (
        <div
          ref={box}
          className="flex flex-col gap-2"
          onKeyDownCapture={(event) => {
            if (event.key === 'Escape') {
              event.preventDefault();
              event.stopPropagation();
              if (!save.isPending) setDraft(undefined);
            }
          }}
        >
          <Suspense
            fallback={
              <p role="status" className="text-sm text-fg-3">
                Loading description editor…
              </p>
            }
          >
            <RichTextEditor
              preset="description"
              value={draft}
              services={services}
              // eslint-disable-next-line jsx-a11y/no-autofocus -- Focus follows the explicit Edit action.
              autoFocus
              ariaLabel="Description"
              readOnly={save.isPending}
              onChange={(markdown) => {
                latest.current = markdown;
              }}
              onSubmit={submit}
            />
          </Suspense>
          <div className="flex gap-2">
            <Button
              size="sm"
              variant="primary"
              disabled={save.isPending}
              onClick={() => {
                // Blur flushes the editor's debounce before the draft is read.
                const active = document.activeElement;
                if (active instanceof HTMLElement && box.current?.contains(active)) active.blur();
                submit(latest.current);
              }}
            >
              Save description
            </Button>
            <Button
              size="sm"
              disabled={save.isPending}
              onClick={() => {
                setDraft(undefined);
              }}
            >
              Cancel
            </Button>
          </div>
          {problem ? (
            <p role="alert" className="text-sm text-bad-ink">
              {problem}
            </p>
          ) : null}
        </div>
      ) : saved === '' ? (
        <p className="text-sm text-fg-3">No description yet.</p>
      ) : (
        <div className="max-w-[68ch] text-md leading-[1.6]">
          <Markdown
            markdown={saved}
            renderRef={(ref, label) => <EntityChip refId={ref} title={label} />}
            renderMention={(handle) => (
              <span className="rounded-sm bg-sunken px-1 text-fg-2">@{handle}</span>
            )}
          />
        </div>
      )}
    </section>
  );
}
