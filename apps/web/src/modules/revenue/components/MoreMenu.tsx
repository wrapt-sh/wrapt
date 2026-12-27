import { Icon, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import { MoreHorizontal } from 'lucide-react';
import { SETTINGS, SETTINGS_LABEL } from '../types';

/** The overflow menu (the mockup's ⋯): Settings with its four pages (D21). */
export function MoreMenu({ source }: { source: string | undefined }) {
  const router = useRouter();
  return (
    <Menu>
      <MenuTrigger
        aria-label="More"
        className="inline-flex h-control w-control cursor-pointer items-center justify-center rounded-sm text-fg-2 hover:bg-hover hover:text-fg"
      >
        <Icon icon={MoreHorizontal} size={16} />
      </MenuTrigger>
      <MenuContent align="end">
        {SETTINGS.map((section) => (
          <MenuItem
            key={section}
            onClick={() => {
              void router.navigate({
                to: '/revenue/settings/$section',
                params: { section },
                search: source ? { source } : {},
              } as never);
            }}
          >
            {`Settings: ${SETTINGS_LABEL[section]}`}
          </MenuItem>
        ))}
      </MenuContent>
    </Menu>
  );
}
