import { defineModule } from '@/shell/sdk';

export default defineModule({
  id: 'notes',
  label: 'notes',
  icon: 'notes',
  basePath: '/notes',
  nav: { placement: 'top', order: 1 },
});
