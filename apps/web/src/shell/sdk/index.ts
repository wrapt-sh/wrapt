export {
  formatRef,
  parseRef,
  parseTextRef,
  refUrl,
  type Anchor,
  type ExternalRef,
  type KeyRef,
  type ParseResult,
  type Ref,
  type RefParseErrorKind,
} from '@wrapt/api-client/refs';
export {
  createExtensionRegistry,
  defineExtensionPoint,
  ExtensionPointError,
  notesSkinPoint,
  type Contribution,
  type ExtensionPoint,
  type ExtensionRegistry,
  type ExtensionRegistryDeps,
  type ExtensionSlot,
  type NotesSkin,
  type NotesSkinChromeProps,
} from './extension-points';
export { anyOf, useThings } from '../plugins/things';
export { usePluginEnabled } from '../plugins/use-plugin-enabled';
/** An empty screen's hint for people who cannot set the module up (PRD-15 section 5.5). */
export { useAwaitsAdminSetup } from '../plugin-setup/use-awaits-admin-setup';
/** The plugins that are enabled now, with the names their modules go by (the composer's Plugins panel). */
export { useEnabledPlugins, type EnabledPlugin } from '../plugins/use-enabled-plugins';
export { EntityChip, type EntityChipProps } from '../entity/EntityChip';
export { EntityLink } from '../entity/EntityLink';
/** Two-line link rows: what the link is, then its name (a task's Links). */
export { EntityRow, LINK_ROW, LinkRowText } from '../entity/EntityRow';
export { Panel, TH, TD } from '../parts/Panel';
export { Dsec, EYEBROW } from '../parts/Dsec';
/** The merges into a contact, with their undo (ADR-0126 section 8): the CRM's pages show them too. */
export { DirectoryMerges } from '../directory/DirectoryMerges';
export { useContact } from '../directory/use-contact';
// Leaf imports: a module must never reach these through modules/index.ts (import cycle).
export { resolveTableScroller, useTableWindow } from '../lists/use-table-window';
export type {
  TableWindow,
  TableWindowEntry,
  TableWindowOptions,
  TableWindowRowProps,
  TableWindowTableProps,
} from '../lists/use-table-window';
export { TableSpacer } from '../lists/TableSpacer';
export { ViewBarSlot, type ViewBarSlotProps } from '../frame/ViewBarSlot';
// The composer parts Home's box shares with Threads (plan E2): on-device dictation (ADR-0127) and
// the `[[` reference picker.
export {
  useDictation,
  type Dictation,
  type DictationOptions,
  type RecognizerClass,
} from './composer/use-dictation';
export { DictationButton, DictationGhost } from './composer/DictationButton';
export { useRefPicker, type RefPick } from './composer/use-ref-picker';
import { lazy } from 'react';
// Unused SDK slots must be tree-shaken, including their preload import closures.
export const ActivityStream = /* @__PURE__ */ lazy(() =>
  import('../comments/ActivityStream').then((m) => ({ default: m.ActivityStream })),
);
// Comment threads for hosts that draw their own markers (Boards' pins) and close and reopen them.
export { useCommentThreads, useResolveThread } from '../comments/anchored';
export type { CommentAnchor, CommentDto, CommentThread } from '../comments/anchored';
export { parseCommentAnchor } from '../comments/api';
export const EditorWarmup = /* @__PURE__ */ lazy(() =>
  import('../editor/EditorWarmup').then((module) => ({ default: module.EditorWarmup })),
);
export type { BacklinksProps } from '../links/Backlinks';
export const Backlinks = /* @__PURE__ */ lazy(() =>
  import('../links/Backlinks').then((m) => ({ default: m.Backlinks })),
);
export type { SavedViewMenuProps } from '../views/SavedViewMenu';
export const SavedViewMenu = /* @__PURE__ */ lazy(() =>
  import('../views/SavedViewMenu').then((module) => ({ default: module.SavedViewMenu })),
);
export const PeoplePicker = /* @__PURE__ */ lazy(() =>
  import('../people/PeoplePicker').then((module) => ({ default: module.PeoplePicker })),
);
export type { PeoplePickerProps } from '../people/PeoplePicker';
export {
  PersonAvatar,
  PersonChip,
  PersonName,
  useAllPeople,
  usePeopleLookup,
  usePerson,
} from '../people/sdk';
export type { PersonAvatarProps } from '../people/sdk';
export type { Person } from '../people/api';
export async function searchPeople(q: string, signal: AbortSignal) {
  const { searchPeople } = await import('../people/search');
  return searchPeople(q, signal);
}
// Mail (ADR-0110): the compose dialog, the Sent panel and the email state, for CRM and Campaigns.
export { ComposeEmailDialog, type ComposeEmailDialogProps } from '../mail/ComposeEmailDialog';
export { SentPanel } from '../mail/SentPanel';
/** Whether a compose draft waits for a path: the page the Google sign-in returns to reopens the dialog. */
export { hasDraft } from '../mail/draftStore';
export { ReconnectEmailButton } from '../mail/ReconnectEmailButton';
export { useEmailState, type EmailStateResult } from '../mail/useEmailState';
export type {
  EmailState,
  MailSourceKind,
  MailSourceRef,
  Recipient,
  SendRequest,
  SendStatus,
} from '../mail/types';
export {
  useShortcut,
  useShortcuts,
  useShortcutScope,
  type ShortcutBinding,
} from '../keyboard/hooks';
// Who pays for AI accounts (OV5d): the dialog, the read and the labels for the Threads pool section.
export { PayerDialog } from '../first-invite/PayerDialog';
export { aiPayerQuery } from '../first-invite/queries';
export {
  formatWhen as formatPayerWhen,
  PAYER_LABEL,
  PERSONAL_SEATS_NOTE,
} from '../first-invite/copy';
export { usePeek } from '../peek/usePeek';
/** Calls back with each ref the server has just recorded as opened (a list of visits reads again). */
export { onVisitRecorded } from '../visit-events';
/** A peek's own menu in the drawer header (`RefSpec.peekLayout: 'rail'`). */
export { PeekActionsSlot } from '../peek/PeekActionsSlot';
export {
  createListContextStore,
  useListContext,
  type ListContext,
  type ListContextLayout,
  type ListContextStore,
  type UseListContextOptions,
} from '../list-context';
export { useEditorServices } from '../editor/services';
export { notify } from '../../data/notify';
/** Registers a cleanup that runs when the person signs out or the user changes. */
export { registerClearHook } from '../../data/session';
export { useCurrentUser } from '../user-hook';
/** The `project` slug module requests carry while isolation is on (none while it is off). */
export { useProjectSlug } from '../projects/selectors';
/** The project of the committed URL (PJ2); `undefined` for a slug outside the bootstrap. */
export { currentProjectSlug, useCurrentProject } from '../projects/selectors';
/** Whether projects are on and the person's active projects with their module switches. */
export { useProjects } from '../projects/selectors';
export type { BootstrapProject } from '../projects/store';
/** The project chip of the mockup (`.prj-chip`): the colour dot and the name. */
export { ProjectChip, ProjectDot } from '../projects/ProjectChip';
/** Switches the app to another project, as the rail's switcher does (PRD-14 5.4). */
export { useOpenInProject, useSwitchProject } from '../projects/use-switch-project';
export { useModuleEnabled } from '../module-hook';
/** Whether the viewport is phone-sized (below 768 px); modules use it for the phone path (OS3e). */
export { usePhoneLayout } from '../frame/use-phone-layout';
/** Sizes a screen's frame to the rest of the window, so its panes scroll and the page does not. */
export { useFillViewport, type FillViewportOptions } from '../frame/use-fill-viewport';
export { useTaskExtras, type TaskExtra } from '../task-extras';
export type { CurrentUser } from '../user';
export { defineModule } from './manifest';
export { useCommand } from '../palette/commands-store';
export { moduleRequest } from '../../data/module-api';
export { seedQuery } from '../../data/seed-query';
export { downloadBlob } from '../download';
export type { HttpMethod, PlatformPath, RequestOptions } from '../../data/api';
export { entityQuery, useEntity } from '../../data/entity';
export {
  auxQueryOptions,
  entityQueryOptions,
  listQueryOptions,
  invalidateQueries,
} from '../../data/bound-queries';
export { useStepUp, type StepUp } from '../auth/StepUp';
export { guardedMutationFn, useWriteState, type WriteState } from '../../data/write-guard';
export {
  useOptimisticPatch,
  type OptimisticPatch,
  type OptimisticPatchOptions,
  type PatchContext,
  type PatchFields,
  type PatchMutationOptions,
} from '../../data/optimistic';
export type {
  AdminGroupId,
  AnyRefSpec,
  ChipIconProps,
  CoreModuleId,
  Command,
  CommandContext,
  EntityPayload,
  EntityQueryOptions,
  ExternalRefSpec,
  HighlightRange,
  HomeSourceClock,
  LaunchAvailability,
  LaunchControlsProps,
  LaunchModeSpec,
  LaunchPill,
  LaunchSubmit,
  LiveRow,
  LiveSourceProps,
  ManifestQueryOptions,
  ModuleGate,
  ModuleId,
  ModuleManifest,
  ModuleSetupOutcome,
  ModuleSetupProps,
  ModuleSetupSpec,
  ModuleNav,
  ModuleTab,
  PersistKey,
  PeekComponentProps,
  PeekTitleProps,
  QueryScope,
  RefComponentProps,
  RefRoute,
  RefSpec,
  Role,
  SearchItem,
  SearchRowProps,
  SectionSpec,
  ShellAdminSectionId,
  SlotComponent,
  TaskExtraProps,
  TaskExtrasSpec,
  StatusItemSpec,
  Suggestion,
  SuggestionPill,
  SuggestionSourceProps,
} from './manifest';
