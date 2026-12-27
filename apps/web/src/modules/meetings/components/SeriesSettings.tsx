import {
  Button,
  Icon,
  Menu,
  MenuCheckboxItem,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuTrigger,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Settings2 } from 'lucide-react';
import { useId } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { useSeriesWrites } from '../hooks/useSeriesWrites';
import { seriesQuery } from '../requests';
import type { SeriesImportMode } from '../types';

const MODES: readonly { value: SeriesImportMode; label: string }[] = [
  { value: 'default', label: 'Import as usual' },
  { value: 'private', label: 'Import as private' },
  { value: 'skip', label: "Don't import" },
];
const rank = (mode: SeriesImportMode): number => MODES.findIndex((m) => m.value === mode);

const LOOSEN = 'Only the organiser or an admin can loosen the import.';
const ADMIN = 'Only the organiser or an admin can change this.';
const ORGANISER = 'Only the organiser can switch automatic tasks.';

/**
 * The series settings (M2) as a small menu: what to do with the occurrences, "1:1 as standard" and
 * "Create tasks automatically". The API decides (D8): the organiser or an admin change anything, an
 * attendee only makes the import stricter, and automatic tasks are the organiser's alone. An item the
 * viewer may not use is disabled and says why.
 */
export function SeriesSettings({ seriesId, title }: { seriesId: string; title: string }) {
  const series = useQuery(seriesQuery(seriesId));
  const writes = useSeriesWrites(seriesId);
  const user = useCurrentUser();
  const reasons = useId();
  const data = series.data;
  const organiser = data?.organiser?.user_id != null && data.organiser.user_id === user.id;
  const canEdit = data?.can_edit === true;
  const canRestrict = data?.can_restrict === true;
  const current = data?.settings.import_mode ?? 'default';
  const off = data === undefined || writes.pending;
  const reasonOf = (disabled: boolean, text: string) => (disabled ? text : undefined);
  const loosens = (mode: SeriesImportMode): boolean => !canEdit && rank(mode) <= rank(current);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex min-w-0 items-center gap-2 text-sm">
        <span className="min-w-0 truncate">{title}</span>
        <span className="ml-auto" />
        <Menu>
          <MenuTrigger
            render={
              <Button
                size="icon"
                variant="ghost"
                aria-label="Series settings"
                disabled={data === undefined}
              >
                <Icon icon={Settings2} size={14} />
              </Button>
            }
          />
          <MenuContent align="end">
            <MenuGroup>
              <MenuGroupLabel>Occurrences</MenuGroupLabel>
              <MenuRadioGroup
                value={current}
                onValueChange={(value) => {
                  void writes.change({ import_mode: value as SeriesImportMode });
                }}
              >
                {MODES.map((mode) => {
                  const blocked = !canRestrict || (mode.value !== current && loosens(mode.value));
                  return (
                    <MenuRadioItem
                      key={mode.value}
                      value={mode.value}
                      disabled={off || blocked}
                      closeOnClick
                      aria-describedby={blocked ? reasons : undefined}
                    >
                      {mode.label}
                    </MenuRadioItem>
                  );
                })}
              </MenuRadioGroup>
            </MenuGroup>
            <MenuSeparator />
            <MenuCheckboxItem
              checked={data?.settings.one_on_one_standard === true}
              disabled={off || !canEdit}
              closeOnClick
              aria-describedby={canEdit ? undefined : reasons}
              onCheckedChange={(checked) => {
                void writes.change({ one_on_one_standard: checked });
              }}
            >
              1:1 as standard
            </MenuCheckboxItem>
            <MenuCheckboxItem
              checked={data?.settings.auto_create_tasks === true}
              disabled={off || !organiser}
              closeOnClick
              aria-describedby={organiser ? undefined : reasons}
              onCheckedChange={(checked) => {
                void writes.change({ auto_create_tasks: checked });
              }}
            >
              Create tasks automatically
            </MenuCheckboxItem>
            <p id={reasons} className="px-2 pt-1 pb-0.5 text-xs text-fg-3">
              {[
                reasonOf(!canEdit, LOOSEN),
                reasonOf(!canEdit, ADMIN),
                reasonOf(!organiser, ORGANISER),
              ]
                .filter(Boolean)
                .join(' ')}
            </p>
          </MenuContent>
        </Menu>
      </div>
      {writes.notice && (
        <span role="alert" className="text-xs text-bad-ink">
          {writes.notice}
        </span>
      )}
    </div>
  );
}
