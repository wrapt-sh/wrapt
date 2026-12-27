import type { NoteActions } from '@wrapt/editor';

/**
 * The "turn the selection into a task" action of the editor (UI5 D8): the selection becomes the
 * title of a new task that links back to this page. It is a Tasks screen, so with Tasks off (PL7)
 * there is no action and the editor shows no such control.
 */
export function turnIntoTaskAction(
  tasksEnabled: boolean,
  noteKey: string,
  go: (search: { new: 1; title?: string; from: string }) => void,
): Pick<NoteActions, 'turnIntoTask'> {
  if (!tasksEnabled) return {};
  return {
    turnIntoTask: (text) => {
      const title = text.replace(/\s+/g, ' ').trim().slice(0, 200);
      go({ new: 1, ...(title ? { title } : {}), from: noteKey });
    },
  };
}
