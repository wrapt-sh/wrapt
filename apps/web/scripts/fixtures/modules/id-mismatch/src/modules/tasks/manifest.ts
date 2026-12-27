import { defineModule } from '@/shell/sdk';

export default defineModule({
  id: 'notes',
  label: 'tasks',
  icon: 'tasks',
  basePath: '/tasks',
  nav: { placement: 'top', order: 1 },
});
