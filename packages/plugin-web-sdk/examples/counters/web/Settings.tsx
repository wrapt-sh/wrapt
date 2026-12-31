import { Panel, useCurrentUser } from '@wrapt/plugin-web-sdk';

export default function Settings() {
  const user = useCurrentUser();
  return (
    <Panel title="Counters">
      <p className="text-md text-fg-2">Every counter counts for {user.name}.</p>
    </Panel>
  );
}
