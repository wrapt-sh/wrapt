import type { SkillSummary } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useState } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { refreshThreads } from '../context/write';
import { errorDetail } from '../errors';
import { projectSkillsQuery, skillVersionsQuery } from './queries';
import { deleteSkill } from './requests';

/** Delete skill (mockup `MODALS['skill-del']`): says which projects lose it and how many versions go. */
export function SkillDeleteDialog({
  skill,
  onClose,
  onDeleted,
}: {
  skill: SkillSummary;
  onClose: () => void;
  onDeleted: () => void;
}) {
  const projects = useQuery(projectSkillsQuery());
  const versions = useQuery(skillVersionsQuery(skill.id ?? ''));
  const [failure, setFailure] = useState<string | null>(null);
  const used = (projects.data ?? []).filter((p) => p.skills.includes(skill.name));
  const count = versions.data?.length ?? skill.latest_version ?? 1;
  const remove = useMutation({
    mutationFn: guardedMutationFn(() => deleteSkill(skill.id ?? '')),
    retry: false,
    onSuccess: () => {
      refreshThreads();
      notify({ title: `Deleted ${skill.name}` });
      onDeleted();
    },
    onError: (error) => {
      setFailure(errorDetail(error, 'Could not delete the skill.'));
    },
  });
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Delete {skill.name}?</DialogTitle>
        </DialogHeader>
        <div className="flex flex-col gap-3 px-5 py-3">
          <div className="flex items-start gap-2 rounded-[7px] bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))] px-3 py-2.25 text-[12.5px]">
            <Icon icon={Info} size={14} className="mt-px shrink-0 text-fg-3" />
            <span>
              {used.length > 0
                ? `Used by ${used.map((p) => p.name).join(', ')}; it is removed from their skillsets. `
                : ''}
              All {count} version{count === 1 ? '' : 's'} are deleted. Running threads keep their
              copy.
            </span>
          </div>
          {failure ? (
            <p role="alert" className="text-md text-bad-ink">
              {failure}
            </p>
          ) : null}
        </div>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="button"
            className="text-bad-ink"
            disabled={remove.isPending}
            onClick={() => {
              setFailure(null);
              remove.mutate();
            }}
          >
            Delete skill
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
