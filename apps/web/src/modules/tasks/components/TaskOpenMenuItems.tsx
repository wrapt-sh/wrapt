import { MenuItem, MenuSeparator } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import type { TaskSummary } from '../types';

export function TaskOpenMenuItems({
  task,
  onOpen,
}: {
  task: TaskSummary;
  onOpen?: ((task: TaskSummary) => void) | undefined;
}) {
  const [copied, setCopied] = useState('');
  return (
    <>
      <MenuItem
        render={<Link to="/tasks/$key" params={{ key: task.key }} aria-label="Open" />}
        onClick={(event) => {
          if (
            onOpen &&
            event.button === 0 &&
            !event.metaKey &&
            !event.ctrlKey &&
            !event.shiftKey &&
            !event.altKey
          ) {
            event.preventDefault();
            onOpen(task);
          }
        }}
      >
        Open
      </MenuItem>
      <MenuItem
        render={<Link to="/tasks/$key" params={{ key: task.key }} aria-label="Open full page" />}
      >
        Open full page
      </MenuItem>
      <MenuItem
        onClick={() => {
          void navigator.clipboard.writeText(task.key).then(
            () => {
              setCopied(`Copied ${task.key}`);
            },
            () => {
              setCopied('Could not copy to the clipboard.');
            },
          );
        }}
      >
        Copy key
      </MenuItem>
      <span role="status" className="sr-only">
        {copied}
      </span>
      <MenuSeparator />
    </>
  );
}
