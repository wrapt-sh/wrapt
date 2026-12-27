import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import {
  SegmentedControl,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { guardedMutationFn, notify, useStepUp } from '@/shell/sdk';
import { errorDetail } from '../errors';
import { agentName, sizeLabel } from '../format';
import { refreshThreads } from '../context/write';
import type { SandboxSize, ThreadAgent } from '../types';
import { AdminPanel } from './Frame';
import { settingQuery, type Setting } from './queries';
import { patchSetting } from './requests';

/*
 * Admin > Threads (D11, mockup `threadSettingsBody`): the defaults of a new thread. Each control
 * is one runtime setting; a change is one PATCH with `If-Match`. A refused step-up opens the
 * shell's flow, a `412` refetches and says what changed.
 */

const AGENT_KEY = 'threads.default_agent';
const SIZE_KEY = 'threads.default_size';
const AGENTS: readonly ThreadAgent[] = ['claude', 'codex', 'opencode'];
const SIZES: readonly SandboxSize[] = ['2x8', '4x16', '8x32'];

const asAgent = (value: unknown): ThreadAgent => AGENTS.find((a) => a === value) ?? 'claude';
const asSize = (value: unknown): SandboxSize => SIZES.find((s) => s === value) ?? '4x16';

/** What a successful change says (a toast). */
const done = {
  [AGENT_KEY]: (value: string) => `New threads now default to ${agentName(asAgent(value))}`,
  [SIZE_KEY]: (value: string) => `New threads now start on ${sizeLabel(asSize(value))}`,
} as const;

/** Reads a setting, and writes a new value with its version; a 412 refetches and says so. */
function useSetting(key: typeof AGENT_KEY | typeof SIZE_KEY) {
  const query = useQuery(settingQuery(key));
  const stepUp = useStepUp();
  const write = useMutation<Setting, Error, string>({
    mutationFn: guardedMutationFn(
      (value: string) => {
        if (!query.data) return Promise.reject(new Error('The setting is not loaded.'));
        return patchSetting(query.data, value, newIdempotencyKey());
      },
      { maintenanceExempt: true },
    ),
    retry: false,
    onSuccess: (_updated, value) => {
      stepUp.dismiss();
      notify({ title: done[key](value) });
      void query.refetch();
      refreshThreads();
    },
    onError: (error) => {
      if (stepUp.handle(error)) return;
      if (toApiError(error).kind === 'version_conflict') {
        void query.refetch().then((fresh) => {
          const now = fresh.data?.effective;
          notify({
            title: 'Changed by someone else',
            ...(now === undefined
              ? {}
              : { description: `${done[key](typeof now === 'string' ? now : '')}.` }),
          });
        });
        return;
      }
      notify({
        title: 'Could not change the setting',
        description: errorDetail(error, 'Try again.'),
      });
    },
  });
  const shown = write.isPending ? write.variables : query.data?.effective;
  return { query, write, stepUp, shown };
}

function SetRow({
  title,
  help,
  children,
}: {
  title: string;
  help: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-4 border-b border-line py-3 first:pt-0 last:border-b-0 last:pb-0 max-[700px]:flex-col max-[700px]:items-start">
      <div className="flex min-w-0 flex-col gap-0.5">
        <div className="text-md font-medium">{title}</div>
        <div className="max-w-[60ch] text-sm text-fg-3">{help}</div>
      </div>
      {children}
    </div>
  );
}

export function ThreadSettingsSection() {
  const agent = useSetting(AGENT_KEY);
  const size = useSetting(SIZE_KEY);
  const loading = agent.query.isPending || size.query.isPending;
  const failed = agent.query.isError || size.query.isError;
  return (
    <AdminPanel title="New threads">
      <div className="flex flex-col gap-3 px-3.5 pb-3.5">
        {loading ? <p className="text-md text-fg-3">Loading the defaults…</p> : null}
        {failed ? <p className="text-md text-fg-2">Could not load the defaults.</p> : null}
        {!loading && !failed ? (
          <div className="flex flex-col">
            <SetRow
              title="Default agent"
              help="People can switch it per thread under Advanced options. OpenCode needs an Anthropic or OpenAI API key in AI accounts."
            >
              <SegmentedControl
                label="Default agent"
                value={asAgent(agent.shown)}
                options={AGENTS.map((a) => ({ value: a, label: agentName(a) }))}
                onValueChange={(value) => {
                  if (value !== asAgent(agent.shown)) agent.write.mutate(value);
                }}
              />
            </SetRow>
            <SetRow title="Default machine" help="The size a new thread starts with.">
              <Select
                items={SIZES.map((s) => ({ value: s, label: sizeLabel(s) }))}
                value={asSize(size.shown)}
                onValueChange={(value) => {
                  if (value !== null && value !== asSize(size.shown)) size.write.mutate(value);
                }}
              >
                <SelectTrigger aria-label="Default machine" className="w-auto min-w-40">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {SIZES.map((s) => (
                    <SelectItem key={s} value={s}>
                      {sizeLabel(s)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </SetRow>
          </div>
        ) : null}
        {agent.stepUp.prompt}
        {size.stepUp.prompt}
      </div>
    </AdminPanel>
  );
}
