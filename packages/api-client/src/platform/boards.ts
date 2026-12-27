/*
 * The Boards DTOs (BD3 T9), the way `threads.ts` does it: every REST type is the generated OpenAPI
 * schema (`components['schemas']`), nothing is mirrored by hand. They live in this package because
 * the MSW mocks and the tests read them and may not import `src/modules/**`. The server writes an
 * `Option` field as `null`, but OpenAPI marks it optional, so the screens read `field ?? null`.
 * `Board` and `BoardColumn` are the CRM's, so the Boards DTOs keep their own names.
 */
import type { components } from '../generated/schema.ts';

type Schemas = components['schemas'];

export type AgentPolicy = Schemas['AgentPolicy'];
export type BoardRole = Schemas['BoardRole'];
export type BoardVisibility = Schemas['BoardVisibility'];
export type BoardRecord = Schemas['BoardRecord'];
export type BoardPage = Schemas['BoardPage'];
export type BoardPatchBody = Schemas['BoardPatchBody'];
export type CreateBoardBody = Schemas['CreateBoardBody'];
export type DuplicateBoardBody = Schemas['DuplicateBoardBody'];
export type SaveAsTemplateBody = Schemas['SaveAsTemplateBody'];
export type BoardMember = Schemas['BoardMember'];
export type BoardMemberList = Schemas['BoardMemberList'];
export type AddBoardMemberBody = Schemas['AddBoardMemberBody'];
export type BoardMemberPatchBody = Schemas['BoardMemberPatchBody'];
export type BoardTemplate = Schemas['BoardTemplate'];
export type BoardTemplateList = Schemas['BoardTemplateList'];
export type TemplateKind = Schemas['TemplateKind'];
export type TemplatePreview = Schemas['TemplatePreview'];
export type PreviewShape = Schemas['PreviewShape'];
export type BoardVersion = Schemas['BoardVersion'];
export type BoardVersionDetail = Schemas['BoardVersionDetail'];
export type BoardVersionList = Schemas['BoardVersionList'];
export type BoardVersionKind = Schemas['VersionKind'];
export type CreateVersionBody = Schemas['CreateVersionBody'];
export type RestoreOutcome = Schemas['RestoreOutcome'];
export type BoardFolder = Schemas['BoardFolder'];
export type BoardFolderList = Schemas['BoardFolderList'];
export type CreateBoardFolderBody = Schemas['CreateBoardFolderBody'];
export type BoardFolderPatchBody = Schemas['BoardFolderPatchBody'];
