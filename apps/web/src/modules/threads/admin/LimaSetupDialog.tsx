import type { LimaSetupBody, LimaSizes } from '@wrapt/api-client/platform';
import { Checkbox, Input } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useId, useState } from 'react';
import { guardedMutationFn, notify, useStepUp } from '@/shell/sdk';
import { errorDetail } from '../errors';
import { fieldErrors } from '../form-errors';
import { Field, Shell } from './DialogParts';
import { refreshLima } from './lima-refresh';
import { setupLimaRunner } from './requests';
import { Note } from './RunnerParts';

/** A size field as the person typed it; empty leaves the server's default. */
const sizeOf = (text: string): number | undefined => {
  const value = Number(text);
  return text.trim() === '' || !Number.isFinite(value) ? undefined : value;
};

/**
 * Set up Lima (OV4i, mockup `MODALS.rnlima`): the VM's sizes, the warning that threads of
 * different people share it, and the acknowledgement the server requires. Setting up needs a
 * recent sign-in, so a stale one shows the prompt here and keeps what was typed. The dialog opens
 * from the panel's Set up Lima and, after a failure, Try again.
 */
export function LimaSetupDialog({ sizes, onClose }: { sizes: LimaSizes; onClose: () => void }) {
  const ids = useId();
  const stepUp = useStepUp();
  const [cpus, setCpus] = useState(String(sizes.cpus));
  const [memory, setMemory] = useState(String(sizes.memory_gib));
  const [disk, setDisk] = useState(String(sizes.disk_gib));
  const [ack, setAck] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const setup = useMutation({
    mutationFn: guardedMutationFn(setupLimaRunner),
    retry: false,
    onSuccess: () => {
      notify({ title: 'Setting up Lima' });
      void refreshLima();
      onClose();
    },
  });

  const submit = () => {
    if (!ack) return;
    setFailure(null);
    setErrors({});
    stepUp.dismiss();
    const [c, m, d] = [sizeOf(cpus), sizeOf(memory), sizeOf(disk)];
    const body: LimaSetupBody = {
      acknowledge: true,
      ...(c === undefined ? {} : { cpus: c }),
      ...(m === undefined ? {} : { memory_gib: m }),
      ...(d === undefined ? {} : { disk_gib: d }),
    };
    setup.mutate(body, {
      onError: (error) => {
        if (stepUp.handle(error)) return;
        const fields = fieldErrors(error);
        setErrors(fields);
        if (Object.keys(fields).length === 0)
          setFailure(errorDetail(error, 'Could not set up Lima.'));
      },
    });
  };

  return (
    <Shell
      title="Set up Lima"
      description="A Linux virtual machine on this Mac for threads."
      onClose={onClose}
      onSubmit={submit}
      submit="Set up"
      busy={setup.isPending || !ack}
      error={failure}
    >
      <Field label="CPUs" htmlFor={`${ids}-cpus`} error={errors['cpus']}>
        <Input
          id={`${ids}-cpus`}
          type="number"
          value={cpus}
          aria-invalid={errors['cpus'] !== undefined}
          onChange={(e) => {
            setCpus(e.target.value);
          }}
        />
      </Field>
      <Field label="Memory in GB" htmlFor={`${ids}-memory`} error={errors['memory_gib']}>
        <Input
          id={`${ids}-memory`}
          type="number"
          value={memory}
          aria-invalid={errors['memory_gib'] !== undefined}
          onChange={(e) => {
            setMemory(e.target.value);
          }}
        />
      </Field>
      <Field
        label="Disk in GB"
        htmlFor={`${ids}-disk`}
        hint="An existing VM keeps its size."
        error={errors['disk_gib']}
      >
        <Input
          id={`${ids}-disk`}
          type="number"
          value={disk}
          aria-invalid={errors['disk_gib'] !== undefined}
          onChange={(e) => {
            setDisk(e.target.value);
          }}
        />
      </Field>
      <Note icon={Info} warn>
        Threads of different people share this VM, so one can reach another’s data.
      </Note>
      {errors['acknowledge'] === undefined ? null : (
        <p role="alert" className="text-sm text-bad-ink">
          {errors['acknowledge']}
        </p>
      )}
      {stepUp.prompt}
      <div className="flex items-center gap-2 text-md">
        <Checkbox
          id={`${ids}-ack`}
          aria-label="I understand the risk and accept it for this runner"
          checked={ack}
          onCheckedChange={(on) => {
            setAck(on);
          }}
        />
        <label htmlFor={`${ids}-ack`}>I understand the risk and accept it for this runner</label>
      </div>
    </Shell>
  );
}
