import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Menu,
  MenuContent,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from '@wrapt/ui';
import { MoreHorizontal } from 'lucide-react';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import { transcriptDownloadUrl } from '../requests';
import type { TranscriptFormat } from '../types';
import type { MeetingWrites } from '../hooks/useMeetingWrites';
import type { MeetingDetail } from '../types';

/** What the menu would offer; empty when the viewer may do nothing to this meeting. */
export function menuActions(meeting: MeetingDetail) {
  const caps = meeting.capabilities;
  const skipped = meeting.import.decision === 'skip';
  return {
    visibility: caps.owner && !skipped,
    skip: caps.skip && !skipped,
    unskip: caps.skip && skipped,
    regenerate: caps.regenerate && !skipped && meeting.insights_state !== 'waiting_eu_route',
    // The API has no flag of its own for this: the owner, or an admin (who is what `can_decide_crm`
    // names too). The server decides; a refusal comes back as the notice.
    remove: caps.owner || caps.can_decide_crm === true,
    // Anyone who can read the meeting may take its transcript, when it has one.
    download: !skipped && meeting.captures.length > 0,
  };
}

const FORMATS: readonly { format: TranscriptFormat; label: string }[] = [
  { format: 'txt', label: 'Download transcript (.txt)' },
  { format: 'md', label: 'Download transcript (.md)' },
  { format: 'vtt', label: 'Download transcript (.vtt)' },
];

/**
 * The small "More" button at the right of the header (an intentional difference from the mockup,
 * which has no place for these): make private or standard (the meeting owner), Don't import and its
 * confirmation (a participant), Unskip, Regenerate insights, Download transcript (TXT, Markdown,
 * WebVTT) and Delete meeting with its confirmation (the owner or an admin). Shown only when something
 * is allowed.
 */
export function MeetingMenu({
  meeting,
  writes,
}: {
  meeting: MeetingDetail;
  writes: MeetingWrites;
}) {
  const [confirming, setConfirming] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const navigate = useNavigate();
  const actions = menuActions(meeting);
  if (!Object.values(actions).some(Boolean)) return null;
  return (
    <>
      <Menu>
        <MenuTrigger
          render={
            <Button size="icon" aria-label="More actions" disabled={writes.pending}>
              <Icon icon={MoreHorizontal} size={15} />
            </Button>
          }
        />
        <MenuContent align="end">
          {actions.visibility && (
            <MenuItem
              onClick={() => {
                void writes.setVisibility(meeting.private ? 'standard' : 'private');
              }}
            >
              {meeting.private ? 'Make standard' : 'Make private'}
            </MenuItem>
          )}
          {actions.skip && (
            <MenuItem
              onClick={() => {
                setConfirming(true);
              }}
            >
              Don't import
            </MenuItem>
          )}
          {actions.unskip && (
            <MenuItem
              onClick={() => {
                void writes.unskip();
              }}
            >
              Unskip
            </MenuItem>
          )}
          {actions.regenerate && (
            <MenuItem
              onClick={() => {
                void writes.regenerate();
              }}
            >
              Regenerate insights
            </MenuItem>
          )}
          {actions.download && (
            <>
              {(actions.visibility || actions.skip || actions.unskip || actions.regenerate) && (
                <MenuSeparator />
              )}
              {FORMATS.map(({ format, label }) => (
                <MenuItem
                  key={format}
                  render={
                    <a href={transcriptDownloadUrl(meeting.key, format)} download>
                      {label}
                    </a>
                  }
                />
              ))}
            </>
          )}
          {actions.remove && (
            <>
              <MenuSeparator />
              <MenuItem
                className="text-bad-ink data-highlighted:text-bad-ink"
                onClick={() => {
                  setDeleting(true);
                }}
              >
                Delete meeting
              </MenuItem>
            </>
          )}
        </MenuContent>
      </Menu>
      {deleting && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setDeleting(false);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete this meeting?</DialogTitle>
              <DialogDescription>
                The notes, transcript, recording, insights and action items are removed from Wrapt
                for everyone. This cannot be undone.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button
                variant="ghost"
                onClick={() => {
                  setDeleting(false);
                }}
              >
                Cancel
              </Button>
              <Button
                variant="primary"
                disabled={writes.pending}
                onClick={() => {
                  setDeleting(false);
                  void writes.remove(() => navigate({ to: '/meetings' }));
                }}
              >
                Delete
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
      {confirming && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setConfirming(false);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Don't import this meeting?</DialogTitle>
              <DialogDescription>
                The notes, transcript, insights and action items imported from this meeting will be
                removed from Wrapt.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button
                variant="ghost"
                onClick={() => {
                  setConfirming(false);
                }}
              >
                Cancel
              </Button>
              <Button
                variant="primary"
                disabled={writes.pending}
                onClick={() => {
                  setConfirming(false);
                  void writes.skip(meeting.capabilities.owner ? 'manual_skip' : 'objection');
                }}
              >
                Don't import
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
