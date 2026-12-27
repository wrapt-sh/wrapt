import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useRef, useState, type ReactNode } from 'react';
import { notify } from '@/shell/sdk';
import { importAttendees, invalidateCampaign } from '../api';
import {
  csvFileProblem,
  importBody,
  invalidReasonText,
  labelProblem,
  summaryLines,
  urlProblem,
  type ImportForm,
} from '../attendee-model';
import { typeLabel } from '../model';
import type { AttendeeImport, Campaign } from '../types';
import { actionErrorText } from './action-error';
import { TablePanel, TD, TH } from './ListParts';
import { Field } from './NewCampaignDialog';

/** Reads a chosen file as text in the browser (nothing is uploaded as a file). */
function readText(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      resolve(typeof reader.result === 'string' ? reader.result : '');
    };
    reader.onerror = () => {
      reject(new Error('The file could not be read.'));
    };
    reader.readAsText(file);
  });
}

const KEY_CHIP = 'rounded-sm border border-line px-1.5 font-mono text-[11.5px] text-fg-2';

function Group({
  title,
  note,
  count,
  head,
  children,
}: {
  title: string;
  note: string;
  count: number;
  head: string[];
  children: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-baseline gap-2">
        <h3 className="text-[13px] font-semibold">{title}</h3>
        <span className="text-[12px] text-fg-3">{count}</span>
        <span className="flex-1" />
        <span className="text-[12px] text-fg-3">{note}</span>
      </div>
      <TablePanel>
        <table aria-label={title} className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              {head.map((h) => (
                <th key={h} className={TH}>
                  {h}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {count === 0 ? (
              <tr>
                <td colSpan={head.length} className={`${TD} text-fg-3`}>
                  None
                </td>
              </tr>
            ) : (
              children
            )}
          </tbody>
        </table>
      </TablePanel>
    </div>
  );
}

/** The four groups of a dry run, as the mockup's `cpImport` sections. */
function Groups({ result }: { result: AttendeeImport }) {
  const people = (rows: AttendeeImport['linked']) =>
    rows.map((r) => (
      <tr key={r.row} className="group/row">
        <td className={`${TD} text-fg-3`}>Row {r.row}</td>
        <td className={TD}>{r.name}</td>
        <td className={TD}>
          <span className={KEY_CHIP}>{r.person_key}</span>
        </td>
      </tr>
    ));
  return (
    <>
      <Group
        title="Will be linked"
        note="Matched by email to an existing person."
        count={result.linked.length}
        head={['Row', 'Name', 'Person']}
      >
        {people(result.linked)}
      </Group>
      <Group
        title="Already linked"
        note="Skipped: nothing changes."
        count={result.already_linked.length}
        head={['Row', 'Name', 'Person']}
      >
        {people(result.already_linked)}
      </Group>
      <Group
        title="Suggested"
        note="Shown for review only. Nobody is created or linked from these."
        count={result.suggested.length}
        head={['Row', 'Name', 'Email']}
      >
        {result.suggested.map((r) => (
          <tr key={r.row} className="group/row">
            <td className={`${TD} text-fg-3`}>Row {r.row}</td>
            <td className={TD}>{r.name ?? <span className="text-fg-3">No name</span>}</td>
            <td className={`${TD} font-mono`}>{r.email}</td>
          </tr>
        ))}
      </Group>
      <Group
        title="Invalid"
        note="Skipped with the reason shown."
        count={result.invalid.length}
        head={['Row', 'Why']}
      >
        {result.invalid.map((r) => (
          <tr key={r.row} className="group/row">
            <td className={TD}>Row {r.row}</td>
            <td className={`${TD} text-fg-2`}>{invalidReasonText(r.reason)}</td>
          </tr>
        ))}
      </Group>
    </>
  );
}

/**
 * Import attendees (mockup `cpImport`): choose a CSV (read in the browser, at most 1 MiB), say
 * where it comes from, preview (a dry run that changes nothing) and confirm. Suggested people
 * are shown for review and never created. Changing the file, the label or the link drops the
 * preview. A refused call (403 for the PII data class, 422) is shown inline. Mount it per use.
 */
export function AttendeeImportDialog({
  campaign,
  open,
  onOpenChange,
}: {
  campaign: Campaign;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const id = useId();
  const picker = useRef<HTMLInputElement>(null);
  const [fileName, setFileName] = useState<string>();
  const [csv, setCsv] = useState('');
  const [label, setLabel] = useState('');
  const [url, setUrl] = useState('');
  const [fileProblem, setFileProblem] = useState<string>();
  const [problem, setProblem] = useState<string>();
  // A preview is bound to the exact form it was made for; confirm sends that form, not the inputs.
  const [previewed, setPreviewed] = useState<{ form: ImportForm; result: AttendeeImport }>();
  const preview = previewed?.result;
  // Bumped on every edit: a dry run that started before it is stale when it comes back.
  const epoch = useRef(0);
  // Bumped on every file choice: a slower read of an earlier file must not replace the newer one.
  const reads = useRef(0);
  const [done, setDone] = useState<AttendeeImport>();

  const form: ImportForm = { csv, label, url };
  const formProblem =
    csv === '' || labelProblem(label) !== undefined || urlProblem(url) !== undefined;
  const edited = () => {
    epoch.current += 1;
    setPreviewed(undefined);
    setProblem(undefined);
  };

  const run = useMutation({
    mutationFn: (v: { form: ImportForm; dryRun: boolean; epoch: number }) =>
      importAttendees(campaign.key, importBody(v.form, v.dryRun)),
    onSuccess: (result, v) => {
      if (v.dryRun) {
        if (v.epoch === epoch.current) setPreviewed({ form: v.form, result });
      } else {
        setPreviewed(undefined);
        setDone(result);
        void invalidateCampaign(campaign.key);
      }
    },
    onError: (e, v) => {
      if (v.dryRun && v.epoch !== epoch.current) return;
      if (toApiError(e).status === 403) notify({ title: actionErrorText(e) });
      setProblem(actionErrorText(e));
    },
  });

  async function choose(file: File | undefined) {
    edited();
    reads.current += 1;
    const mine = reads.current;
    if (!file) return;
    const refused = csvFileProblem(file);
    setFileProblem(refused);
    if (refused !== undefined) {
      setFileName(undefined);
      setCsv('');
      return;
    }
    try {
      const text = await readText(file);
      if (mine !== reads.current) return;
      setCsv(text);
      setFileName(file.name);
    } catch {
      if (mine !== reads.current) return;
      setCsv('');
      setFileName(undefined);
      setFileProblem('The file could not be read.');
    }
  }

  const linkCount = preview?.linked.length ?? 0;
  const error = fileProblem ?? problem;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[720px]">
        <DialogHeader>
          <DialogTitle className="text-[16px]">Import attendees</DialogTitle>
          <DialogDescription className="text-sm text-fg-3">
            {campaign.key} · {typeLabel(campaign.type)}. Linked people get the Event import basis;
            it is not counted in Sourced, Influenced or Last non-direct.
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {done ? (
            <div className="flex flex-col gap-1.5 rounded-lg border border-line bg-surface p-3">
              <b className="text-[13px]">Import finished</b>
              <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-[12.5px]">
                {summaryLines(done).map(([k, v]) => (
                  <div key={k} className="contents">
                    <dt className="text-fg-3">{k}</dt>
                    <dd>{v}</dd>
                  </div>
                ))}
              </dl>
            </div>
          ) : (
            <>
              <div className="flex items-center gap-2 text-[12.5px]">
                <span className="flex-1">
                  {fileName ? (
                    <>
                      <span className="font-mono">{fileName}</span>
                    </>
                  ) : (
                    <span className="text-fg-3">
                      No file chosen. One row per attendee, with name and email columns.
                    </span>
                  )}
                </span>
                <input
                  ref={picker}
                  type="file"
                  accept=".csv,text/csv"
                  aria-label="CSV file"
                  className="sr-only"
                  onChange={(event) => {
                    void choose(event.target.files?.[0]);
                    event.target.value = '';
                  }}
                />
                <Button
                  size="sm"
                  type="button"
                  onClick={() => {
                    picker.current?.click();
                  }}
                >
                  {fileName ? 'Choose another' : 'Choose CSV'}
                </Button>
              </div>
              <Field
                label="Source label"
                id={`${id}-label`}
                hint="Where the list comes from, for example the webinar name. Kept as evidence."
              >
                <Input
                  id={`${id}-label`}
                  value={label}
                  maxLength={200}
                  onChange={(event) => {
                    setLabel(event.target.value);
                    edited();
                  }}
                />
              </Field>
              <Field label="Link (optional)" id={`${id}-url`}>
                <Input
                  id={`${id}-url`}
                  type="url"
                  value={url}
                  placeholder="https://events.acme.example/list"
                  onChange={(event) => {
                    setUrl(event.target.value);
                    edited();
                  }}
                />
              </Field>
              {urlProblem(url) ? <p className="text-[12px] text-fg-3">{urlProblem(url)}</p> : null}
              {preview ? <Groups result={preview} /> : null}
            </>
          )}
          {error ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              {error}
            </p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button
            type="button"
            onClick={() => {
              onOpenChange(false);
            }}
          >
            {done ? 'Close' : 'Cancel'}
          </Button>
          {done ? null : (
            <>
              <Button
                type="button"
                disabled={formProblem || run.isPending}
                onClick={() => {
                  setProblem(undefined);
                  run.mutate({ form, dryRun: true, epoch: epoch.current });
                }}
              >
                Preview
              </Button>
              {preview && linkCount > 0 ? (
                <Button
                  type="button"
                  variant="primary"
                  disabled={run.isPending}
                  onClick={() => {
                    setProblem(undefined);
                    run.mutate({ form: previewed.form, dryRun: false, epoch: epoch.current });
                  }}
                >
                  {`Link ${String(linkCount)} ${linkCount === 1 ? 'person' : 'people'}`}
                </Button>
              ) : null}
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
