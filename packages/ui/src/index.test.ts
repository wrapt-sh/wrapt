import { describe, expect, expectTypeOf, it } from 'vitest';
import * as ui from './index';
import type { AvatarProps, DialogContentProps, DrawerContentProps } from './index';

describe('@wrapt/ui entry', () => {
  it('exports cn', () => {
    expect(typeof ui.cn).toBe('function');
  });

  it('exports the theme helpers', () => {
    expect(typeof ui.applyThemePreference).toBe('function');
    expect(typeof ui.readThemePreference).toBe('function');
    expect(ui.THEME_STORAGE_KEY).toBe('wrapt.theme');
  });

  it('exports exactly the public API (adding or removing an export is a deliberate change)', () => {
    expect(Object.keys(ui).sort()).toEqual(
      [
        // helpers
        'THEME_STORAGE_KEY',
        'applyThemePreference',
        'initialsOf',
        'cn',
        'readThemePreference',
        'useVirtualRows',
        'virtualAnchor',
        'wordDiff',
        // glyphs and icons
        'AGENT_VALUES',
        'AgentMark',
        'Icon',
        'Logo',
        'PRIORITY_VALUES',
        'PriorityGlyph',
        'STATUS_VALUES',
        'StatusGlyph',
        // components
        'Avatar',
        'Button',
        'buttonVariants',
        'Calendar',
        'Combobox',
        'formatCalendarDate',
        'Command',
        'CommandDialog',
        'CommandEmpty',
        'CommandFooter',
        'CommandGroup',
        'CommandGroupLabel',
        'CommandInput',
        'CommandItem',
        'CommandList',
        'CommandStatus',
        'Kanban',
        'CODE_DIFF_COLLAPSE_LINES',
        'Checkbox',
        'CodeDiff',
        'Dialog',
        'DialogBody',
        'DialogClose',
        'DialogContent',
        'DialogDescription',
        'DialogFooter',
        'DialogHeader',
        'DialogTitle',
        'DialogTrigger',
        'Drawer',
        'DrawerBody',
        'DrawerClose',
        'DrawerContent',
        'DrawerDescription',
        'DrawerFooter',
        'DrawerHeader',
        'DrawerTitle',
        'DrawerTrigger',
        'FieldDiff',
        'Input',
        'Kbd',
        'Markdown',
        'Meter',
        'Menu',
        'MenuCheckboxItem',
        'MenuContent',
        'MenuGroup',
        'MenuGroupLabel',
        'MenuItem',
        'MenuRadioGroup',
        'MenuRadioItem',
        'MenuSeparator',
        'MenuShortcut',
        'MenuSub',
        'MenuSubContent',
        'MenuSubTrigger',
        'MenuTrigger',
        'PILL_VARIANTS',
        'ProseDiff',
        'Pill',
        'PickerList',
        'Popover',
        'PopoverClose',
        'PopoverContent',
        'PopoverDescription',
        'PopoverTitle',
        'PopoverTrigger',
        'RadioCardGroup',
        'SegmentedControl',
        'Select',
        'SelectContent',
        'SelectGroup',
        'SelectGroupLabel',
        'SelectItem',
        'SelectLabel',
        'SelectSeparator',
        'SelectTrigger',
        'SelectValue',
        'Spinner',
        'Switch',
        'Tabs',
        'TabsList',
        'TabsPanel',
        'TabsTab',
        'Textarea',
        'Toaster',
        'Tooltip',
        'TooltipContent',
        'TooltipProvider',
        'TooltipTrigger',
        'UNSOLICITED_WINDOW_MS',
        'useToast',
      ].sort(),
    );
  });

  it('exports the content prop types of Dialog and Drawer', () => {
    expectTypeOf<DialogContentProps>().toHaveProperty('container');
    expectTypeOf<DrawerContentProps>().toHaveProperty('container');
  });

  it('exports AvatarProps with the mockup sizes and native title', () => {
    expectTypeOf<AvatarProps['size']>().toEqualTypeOf<'sm' | 'lg' | undefined>();
    expectTypeOf<AvatarProps['title']>().toEqualTypeOf<string | undefined>();
  });

  it('exports components that are functions', () => {
    for (const name of ['Button', 'Input', 'Pill', 'Tabs', 'Toaster', 'useToast'] as const) {
      expect(typeof ui[name]).toBe('function');
    }
  });
});
