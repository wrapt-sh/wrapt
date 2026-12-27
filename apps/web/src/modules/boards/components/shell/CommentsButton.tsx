import { Button, Icon } from '@wrapt/ui';
import { MessageSquare } from 'lucide-react';
import { closeComments, openComments, useCommentsOpen } from '../../canvas/comments/panel-state';

/** The board header's "Comments" button (mockup `bd-comments`): opens and closes the list. */
export function CommentsButton() {
  const open = useCommentsOpen();
  return (
    <Button
      variant="ghost"
      size="sm"
      className="h-6 gap-1 px-2 text-fg-2"
      aria-pressed={open}
      onClick={open ? closeComments : openComments}
    >
      <Icon icon={MessageSquare} size={13} />
      Comments
    </Button>
  );
}
