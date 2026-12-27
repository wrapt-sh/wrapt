import { createFileRoute } from '@tanstack/react-router';
import { z } from 'zod';
import { NotesLayout } from '../components/NotesLayout';
import { TrashScreen } from '../components/TrashScreen';

export const Route = createFileRoute('/notes/trash')({
  validateSearch: z.object({}),
  component: TrashRoute,
});

function TrashRoute() {
  return (
    <NotesLayout>
      <TrashScreen />
    </NotesLayout>
  );
}
