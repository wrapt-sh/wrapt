import { defineModule } from '@/shell/sdk';

export default defineModule({
  id: 'acme',
  label: 'acme',
  icon: 'acme',
  basePath: '/acme',
  nav: { placement: 'top', order: 2 },
});
