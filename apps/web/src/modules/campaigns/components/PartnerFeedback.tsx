import { Button, Input, Pill } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { EntityChip, usePluginEnabled } from '@/shell/sdk';
import { addFeedback, feedbackToProduct, feedbackToTask } from '../api';
import type { Campaign, Partner, PartnerFeedback as Feedback } from '../types';
import { reportFailure } from './partner-failure';
import { Eyebrow } from './partner-parts';

function FeedbackRow({
  campaign,
  partner,
  item,
  editable,
  onProblem,
}: {
  campaign: Campaign;
  partner: Partner;
  item: Feedback;
  editable: boolean;
  onProblem: (text: string | undefined) => void;
}) {
  // Creating and opening a task are Tasks calls: Tasks off, a linked task is plain text (PL7).
  const tasksOn = usePluginEnabled('tasks');
  const task = useMutation({
    mutationFn: () => feedbackToTask(campaign.key, partner.id, item.id),
    onError: (error) => {
      reportFailure(error, onProblem);
    },
  });
  const product = useMutation({
    mutationFn: () => feedbackToProduct(campaign.key, partner.id, item.id),
    onError: (error) => {
      reportFailure(error, onProblem);
    },
  });
  return (
    <li className="flex min-w-0 flex-wrap items-center gap-2.5 border-t border-line py-2 first:border-t-0">
      <span className="min-w-0 flex-1">
        {item.quote}
        {item.source === '' ? null : <span className="text-fg-3"> · {item.source}</span>}
      </span>
      {item.task_key !== null ? (
        <>
          <span className="text-fg-3">Task</span>
          {tasksOn ? <EntityChip refId={item.task_key} /> : <span>{item.task_key}</span>}
        </>
      ) : editable && tasksOn ? (
        <Button
          size="sm"
          disabled={task.isPending}
          onClick={() => {
            onProblem(undefined);
            task.mutate();
          }}
        >
          Create task
        </Button>
      ) : null}
      {item.product_feedback ? (
        <Pill variant="ship">Sent to product feedback</Pill>
      ) : editable ? (
        <Button
          size="sm"
          variant="ghost"
          disabled={product.isPending}
          onClick={() => {
            onProblem(undefined);
            product.mutate();
          }}
        >
          Send to product feedback
        </Button>
      ) : null}
    </li>
  );
}

/** "Feedback from this partner" (mockup): the quotes, their routing buttons and the add form. */
export function PartnerFeedback({
  campaign,
  partner,
  feedback,
  editable,
}: {
  campaign: Campaign;
  partner: Partner;
  feedback: readonly Feedback[];
  editable: boolean;
}) {
  const id = useId();
  const [quote, setQuote] = useState('');
  const [source, setSource] = useState('');
  const [problem, setProblem] = useState<string>();
  const add = useMutation({
    mutationFn: () =>
      addFeedback(campaign.key, partner.id, {
        quote: quote.trim(),
        ...(source.trim() === '' ? {} : { source: source.trim() }),
      }),
    onSuccess: () => {
      setQuote('');
      setSource('');
    },
    onError: (error) => {
      reportFailure(error, setProblem);
    },
  });
  const submit = (): void => {
    setProblem(undefined);
    if (quote.trim() === '') {
      setProblem('Write what the partner said.');
      return;
    }
    add.mutate();
  };
  return (
    <section aria-labelledby={`${id}-h`}>
      <div id={`${id}-h`}>
        <Eyebrow>Feedback from this partner</Eyebrow>
      </div>
      {feedback.length === 0 ? (
        <p className="text-fg-3">No feedback yet.</p>
      ) : (
        <ul aria-label="Partner feedback" className="text-[12.5px]">
          {feedback.map((item) => (
            <FeedbackRow
              key={item.id}
              campaign={campaign}
              partner={partner}
              item={item}
              editable={editable}
              onProblem={setProblem}
            />
          ))}
        </ul>
      )}
      {editable ? (
        <form
          className="mt-2 flex flex-wrap gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <Input
            aria-label="Feedback quote"
            className="min-w-[200px] flex-[2]"
            value={quote}
            placeholder="What the partner said"
            onChange={(event) => {
              setQuote(event.target.value);
              setProblem(undefined);
            }}
          />
          <Input
            aria-label="Feedback source"
            className="min-w-[140px] flex-1"
            value={source}
            placeholder="Where (call, email, post)"
            onChange={(event) => {
              setSource(event.target.value);
            }}
          />
          <Button type="submit" disabled={add.isPending}>
            Add feedback
          </Button>
        </form>
      ) : null}
      {problem ? (
        <p role="alert" className="mt-1.5 text-[12.5px] text-bad-ink">
          {problem}
        </p>
      ) : null}
    </section>
  );
}
