import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useEffect, useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { skillsQuery } from '../admin/queries';
import {
  createBody,
  draftPlan,
  emptyDraft,
  nextDraft,
  type DraftPatch,
  type NewThreadDraft,
} from './draft';
import { ModelChip } from './ModelChip';
import { options } from './model-options.fixture';
import { NewPlusMenu } from './NewPlusMenu';
import { PlanFirstTag } from './PlanFirstTag';

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: () => false,
  useCurrentProject: () => undefined,
}));
vi.mock('@tanstack/react-router', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tanstack/react-router')>()),
  useNavigate: () => vi.fn(),
}));

let latest: NewThreadDraft = emptyDraft();

/** The `+` menu, the model chip and the tag row over one draft, as the pane wires them. */
function Pane({ initial = {}, error }: { initial?: DraftPatch; error?: string }) {
  const [draft, setDraft] = useState<NewThreadDraft>({ ...emptyDraft(), ...initial });
  useEffect(() => {
    latest = draft;
  }, [draft]);
  const change = (patch: DraftPatch): void => {
    setDraft((d) => ({ ...d, ...patch }));
  };
  const props = { draft, change, options, project: undefined };
  return (
    <>
      {draftPlan(draft, options, undefined) ? (
        <PlanFirstTag
          onOff={() => {
            change({ plan: false });
          }}
        />
      ) : null}
      <NewPlusMenu {...props} error={error} onAttach={vi.fn()} />
      <ModelChip {...props} />
    </>
  );
}

function show(initial: DraftPatch = {}, error?: string) {
  const client = new QueryClient();
  client.setQueryData(skillsQuery().queryKey, []);
  render(
    <QueryClientProvider client={client}>
      <Pane initial={initial} {...(error ? { error } : {})} />
    </QueryClientProvider>,
  );
}

const planItem = async () => {
  await userEvent.click(screen.getByRole('button', { name: 'Add' }));
  return screen.getByRole('menuitem', { name: /Plan first/ });
};

afterEach(cleanup);

describe('Plan first in the new-thread composer (TC5)', () => {
  it('lists Plan first after Skills, shows the tag and sends plan_first', async () => {
    show();
    await userEvent.click(screen.getByRole('button', { name: 'Add' }));
    const labels = screen.getAllByRole('menuitem').map((i) => i.textContent);
    expect(labels.findIndex((l) => l.startsWith('Plan first'))).toBe(
      labels.findIndex((l) => l.startsWith('Skills')) + 1,
    );
    await userEvent.click(screen.getByRole('menuitem', { name: /Plan first/ }));
    expect(screen.getByText('Plan first')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Turn off plan first' })).toBeInTheDocument();
    const body = createBody(
      { ...latest, text: 'Plan the rework' },
      { options, project: undefined, projectSlug: undefined, tasksOn: false },
    );
    expect(body).toMatchObject({ message: 'Plan the rework', plan_first: true });
  });

  it('shows a check on the item while on, and the x turns it off', async () => {
    show({ plan: true });
    const item = await planItem();
    expect(item.querySelector('svg:last-child')).not.toBeNull();
    await userEvent.keyboard('{Escape}');
    await userEvent.click(screen.getByRole('button', { name: 'Turn off plan first' }));
    expect(screen.queryByRole('button', { name: 'Turn off plan first' })).toBeNull();
    expect(latest.plan).toBe(false);
  });

  it('is disabled with a reason for Codex, and nothing sends plan_first', async () => {
    show({ agent: 'codex', model: 'gpt-6', plan: true });
    const item = await planItem();
    expect(item).toBeDisabled();
    expect(item).toHaveTextContent('Not available for Codex');
    expect(screen.queryByRole('button', { name: 'Turn off plan first' })).toBeNull();
    const body = createBody(
      { ...latest, text: 'Hello' },
      { options, project: undefined, projectSlug: undefined, tasksOn: false },
    );
    expect(body).not.toHaveProperty('plan_first');
  });

  it('turns plan off when the model is changed to one without plan mode', async () => {
    show({ plan: true });
    await userEvent.click(screen.getByRole('button', { name: /Opus 5\.5/ }));
    await userEvent.click(screen.getByRole('tab', { name: 'Codex' }));
    await userEvent.click(screen.getByRole('option', { name: /GPT-6/ }));
    expect(latest.plan).toBeUndefined();
  });

  it('shows the server refusal under the + menu', () => {
    show({}, 'This model has no plan mode.');
    expect(screen.getByRole('alert')).toHaveTextContent('This model has no plan mode.');
  });

  it('goes off after a send', () => {
    expect(nextDraft({ ...emptyDraft(), plan: true, model: 'opus-5-5' }).plan).toBeUndefined();
  });
});
