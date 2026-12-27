import type { Campaign } from '../types';
import { AssetLinks, TrackedLinks } from './LinksSection';
import { TasksSection } from './TasksSection';

/** "Tasks and links" (mockup `cpWork`): the tasks, the tracked links, and the links and assets. */
export function WorkTab({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  return (
    <div className="flex flex-col gap-[22px]">
      <TasksSection campaign={campaign} editable={editable} />
      <TrackedLinks campaign={campaign} editable={editable} />
      <AssetLinks campaign={campaign} editable={editable} />
    </div>
  );
}
