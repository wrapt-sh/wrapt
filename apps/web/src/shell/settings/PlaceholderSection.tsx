import { SectionFrame } from './SectionFrame';

/** A shell section that has no screen yet (Appearance, Shortcuts, Notifications, Connections). */
export function PlaceholderSection({ title, children }: { title: string; children?: string }) {
  return (
    <SectionFrame title={title}>
      <p className="text-md text-fg-2">{children ?? 'This section is not built yet.'}</p>
    </SectionFrame>
  );
}
