import { defineModule } from '@/shell/sdk';

export default defineModule({
  id: 'notes',
  label: 'notes',
  icon: 'notes',
  basePath: '/same',
  nav: { placement: 'top', order: 1 },
});
