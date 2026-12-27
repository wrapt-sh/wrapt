import { render as renderView, type RenderOptions } from '@testing-library/react';
import type { ReactNode } from 'react';
import { TaskPeopleProvider } from './story-people';
import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { panelStoryTask } from './task-panel-story-data';
import { storyViewer } from './story-data';
import { canRestoreSuggestion, SuggestionDetails } from './SuggestionDetails';
import { taskCancellationReasons } from './task-cancellation';

describe('Optional Tasks provenance (H1)', () => {
  it('treats omitted suggestion and AI provenance as absent', () => {
    const task = { ...panelStoryTask };
    delete task.ai_provenance;
    delete task.suggestion;
    delete task.source;
    render(<SuggestionDetails task={task} viewer={storyViewer} />);
    expect(screen.queryByText('AI')).toBeNull();
    expect(screen.getByText('Created manually')).toBeVisible();
    expect(taskCancellationReasons(task)).toEqual(['wont_do', 'duplicate', 'obsolete']);
    task.status = 'canceled';
    task.canceled_at = new Date().toISOString();
    expect(canRestoreSuggestion(task)).toBe(false);
  });

  it('offers the ordinary cancellation reasons for an accepted suggestion', () => {
    const task = {
      ...panelStoryTask,
      status: 'todo' as const,
      suggestion: { edited_by_person: false } as never,
    };
    expect(taskCancellationReasons(task)).toEqual(['wont_do', 'duplicate', 'obsolete']);
    const dismissed = {
      ...task,
      status: 'canceled' as const,
      cancel_reason: 'duplicate' as const,
      archived_at: new Date().toISOString(),
    };
    const acceptedDuplicate = { ...dismissed, archived_at: null };
    expect(taskCancellationReasons(acceptedDuplicate)).toEqual([
      'wont_do',
      'duplicate',
      'obsolete',
    ]);
    expect(taskCancellationReasons(dismissed)).toEqual(['dismissed', 'duplicate']);
  });
});

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: TaskPeopleProvider, ...options });
}
