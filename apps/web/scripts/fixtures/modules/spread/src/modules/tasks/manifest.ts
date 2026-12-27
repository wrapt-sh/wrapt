import { defineModule } from '@/shell/sdk';

export default defineModule({
  id: 'tasks',
  label: 'tasks',
  icon: 'tasks',
  basePath: '/tasks',
  nav: { placement: 'top', order: 1 },
});
