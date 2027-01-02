import { describe, expect, expectTypeOf, it } from 'vitest';
import * as sdk from './index';
import type {
  Anchor,
  BacklinksProps,
  Command,
  CommandContext,
  ComposeEmailDialogProps,
  EmailState,
  EntityChipProps,
  ExternalRef,
  KeyRef,
  ModuleTab,
  ParseResult,
  PatchMutationOptions,
  Ref,
  RefParseErrorKind,
  SearchItem,
  SearchRowProps,
  ShortcutBinding,
  SavedViewMenuProps,
  PeoplePickerProps,
  Person,
  PersonAvatarProps,
} from './index';

describe('shell/sdk public surface (plan 4.9)', () => {
  it('exports exactly these runtime values', () => {
    expect(Object.keys(sdk).sort()).toEqual(
      [
        'ActivityStream',
        'Backlinks',
        'ComposeEmailDialog',
        'ReconnectEmailButton',
        'SentPanel',
        'EditorWarmup',
        'hasDraft',
        'PayerDialog',
        'aiPayerQuery',
        'formatPayerWhen',
        'PAYER_LABEL',
        'PERSONAL_SEATS_NOTE',
        'EntityChip',
        'EntityLink',
        'EntityRow',
        'LINK_ROW',
        'LinkRowText',
        'PeekActionsSlot',
        'SavedViewMenu',
        'ViewBarSlot',
        'anyOf',
        'useThings',
        'useDictation',
        'DictationButton',
        'DictationGhost',
        'useRefPicker',
        'PeoplePicker',
        'DirectoryMerges',
        'useContact',
        'Dsec',
        'EYEBROW',
        'Panel',
        'TH',
        'TD',
        'resolveTableScroller',
        'useTableWindow',
        'TableSpacer',
        'PersonChip',
        'ProjectChip',
        'ProjectDot',
        'PersonName',
        'IntegrationLabel',
        'PersonAvatar',
        'searchPeople',
        'useAllPeople',
        'useAwaitsAdminSetup',
        'usePluginEnabled',
        'useEnabledPlugins',
        'auxQueryOptions',
        'createListContextStore',
        'contribute',
        'currentProjectSlug',
        'defineExtensionPoint',
        'defineModule',
        'notesSkinPoint',
        'taskExtrasPoint',
        'useContributions',
        'onVisitRecorded',
        'downloadBlob',
        'entityQuery',
        'entityQueryOptions',
        'formatRef',
        'guardedMutationFn',
        'invalidateQueries',
        'listQueryOptions',
        'moduleRequest',
        'notify',
        'registerClearHook',
        'seedQuery',
        'parseCommentAnchor',
        'parseRef',
        'parseTextRef',
        'refUrl',
        'useCommand',
        'useCommentThreads',
        'useCurrentProject',
        'useProjectSlug',
        'useCurrentUser',
        'useEditorServices',
        'useEmailState',
        'useListContext',
        'useEntity',
        'useModuleEnabled',
        'useResolveThread',
        'useOptimisticPatch',
        'usePeek',
        'usePhoneLayout',
        'useFillViewport',
        'usePerson',
        'usePeopleLookup',
        'useProjects',
        'useOpenInProject',
        'useSwitchProject',
        'useShortcut',
        'useShortcutScope',
        'useShortcuts',
        'useStepUp',
        'useTaskExtras',
        'useWriteState',
      ].sort(),
    );
  });

  it('exports the ref functions from the one implementation in @wrapt/api-client/refs', async () => {
    const refs = await import('@wrapt/api-client/refs');
    expect(sdk.parseRef).toBe(refs.parseRef);
    expect(sdk.formatRef).toBe(refs.formatRef);
    expect(sdk.parseTextRef).toBe(refs.parseTextRef);
    expect(sdk.refUrl).toBe(refs.refUrl);
  });

  it('exports the listed types', () => {
    expectTypeOf<Ref>().not.toBeAny();
    expectTypeOf<KeyRef>().not.toBeAny();
    expectTypeOf<ExternalRef>().not.toBeAny();
    expectTypeOf<Anchor>().not.toBeAny();
    expectTypeOf<ParseResult<KeyRef>>().not.toBeAny();
    expectTypeOf<RefParseErrorKind>().not.toBeAny();
    expectTypeOf<Command>().not.toBeAny();
    expectTypeOf<CommandContext>().not.toBeAny();
    expectTypeOf<ModuleTab>().not.toBeAny();
    expectTypeOf<SearchItem>().not.toBeAny();
    expectTypeOf<SearchRowProps>().not.toBeAny();
    expectTypeOf<ShortcutBinding>().not.toBeAny();
    expectTypeOf<EntityChipProps>().not.toBeAny();
    expectTypeOf<PatchMutationOptions>()
      .toHaveProperty('body')
      .toEqualTypeOf<Record<string, unknown> | undefined>();
    expectTypeOf<SavedViewMenuProps>().not.toBeAny();
    expectTypeOf<BacklinksProps>().not.toBeAny();
    expectTypeOf<PeoplePickerProps>().not.toBeAny();
    expectTypeOf<ComposeEmailDialogProps>().not.toBeAny();
    expectTypeOf<EmailState>().toEqualTypeOf<'enabled' | 'off' | 'reauth' | 'none'>();
    expectTypeOf<Person>().not.toBeAny();
    expectTypeOf<PersonAvatarProps>().not.toBeAny();
    expectTypeOf<ReturnType<typeof sdk.usePeopleLookup>>().toEqualTypeOf<{
      people: ReadonlyMap<string, Person | null>;
      isLoading: boolean;
    }>();
    expect(true).toBe(true);
  });

  it('exports PeoplePicker as a lazy component', () => {
    expect(sdk.PeoplePicker).toMatchObject({ $$typeof: Symbol.for('react.lazy') });
  });
});
