import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { TaskAssignee } from './TaskAssignee';
import { TaskPeopleProvider } from './story-people';

describe('TaskAssignee (D36)', () => {
  it.each([null, undefined])('renders nothing when unassigned (%s)', (assigneeId) => {
    const { container } = render(<TaskAssignee assigneeId={assigneeId} />, {
      wrapper: TaskPeopleProvider,
    });
    expect(container).toBeEmptyDOMElement();
  });
});
