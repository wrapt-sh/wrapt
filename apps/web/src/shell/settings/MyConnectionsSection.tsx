import { ConnectionsList } from '@/shell/integrations/ConnectionsList';
import { SectionFrame } from './SectionFrame';

/** Settings → My connections: the connectors a member signs in to for themself (plan D1). */
export function MyConnectionsSection() {
  return (
    <SectionFrame title="My connections">
      <ConnectionsList scope="user" />
    </SectionFrame>
  );
}
