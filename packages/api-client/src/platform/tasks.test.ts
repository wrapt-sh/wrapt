import { readFileSync } from 'node:fs';
import { describe, expect, expectTypeOf, it } from 'vitest';
import type { components, paths } from '../generated/schema.ts';
import type * as Tasks from './tasks.ts';

type Schemas = components['schemas'];

describe('Tasks contract after WK1a (H1)', () => {
  it('keeps every server DTO identical to its generated schema', () => {
    expectTypeOf<Tasks.Actor>().toEqualTypeOf<Schemas['Actor']>();
    expectTypeOf<Tasks.TaskStatus>().toEqualTypeOf<Schemas['TaskStatus']>();
    expectTypeOf<Tasks.StatusCategory>().toEqualTypeOf<Schemas['StatusCategory']>();
    expectTypeOf<Tasks.Priority>().toEqualTypeOf<Schemas['Priority']>();
    expectTypeOf<Tasks.CancelReason>().toEqualTypeOf<Schemas['CancelReason']>();
    expectTypeOf<Tasks.TaskVisibility>().toEqualTypeOf<Schemas['TaskVisibility']>();
    expectTypeOf<Tasks.Mode>().toEqualTypeOf<Schemas['Mode']>();
    expectTypeOf<Tasks.OriginChannel>().toEqualTypeOf<Schemas['OriginChannel']>();
    expectTypeOf<Tasks.RelationKind>().toEqualTypeOf<Schemas['RelationKind']>();
    expectTypeOf<Tasks.CompletedWindow>().toEqualTypeOf<Schemas['CompletedWindow']>();
    expectTypeOf<Tasks.Attribution>().toEqualTypeOf<Schemas['Attribution']>();
    expectTypeOf<Tasks.Source>().toEqualTypeOf<Schemas['Source']>();
    expectTypeOf<Tasks.SourceInput>().toEqualTypeOf<Schemas['SourceInput']>();
    expectTypeOf<Tasks.DuplicateHint>().toEqualTypeOf<Schemas['DuplicateHint']>();
    expectTypeOf<Tasks.SuggestionInfo>().toEqualTypeOf<Schemas['SuggestionInfo']>();
    expectTypeOf<Tasks.ChildCounts>().toEqualTypeOf<Schemas['ChildCounts']>();
    expectTypeOf<Tasks.LabelRef>().toEqualTypeOf<Schemas['LabelRef']>();
    expectTypeOf<Tasks.Label>().toEqualTypeOf<Schemas['Label']>();
    expectTypeOf<Tasks.TaskSummary>().toEqualTypeOf<Schemas['TaskSummary']>();
    expectTypeOf<Tasks.Task>().toEqualTypeOf<Schemas['Task']>();
    expectTypeOf<Tasks.TaskAttachment>().toEqualTypeOf<Schemas['TaskAttachment']>();
    expectTypeOf<Tasks.TaskAttachment['created_by_name']>().toEqualTypeOf<
      string | null | undefined
    >();
    expectTypeOf<Tasks.CreateTask>().toEqualTypeOf<Schemas['CreateTask']>();
    expectTypeOf<Tasks.UpdateTask>().toEqualTypeOf<Schemas['UpdateTask']>();
    expectTypeOf<Tasks.DescriptionConflict>().toEqualTypeOf<Schemas['DescriptionConflict']>();
    expectTypeOf<Tasks.TaskPatch>().toEqualTypeOf<Schemas['TaskPatch']>();
    expectTypeOf<Tasks.MoveTask>().toEqualTypeOf<Schemas['MoveTask']>();
    expectTypeOf<Tasks.AcceptSuggestion>().toEqualTypeOf<Schemas['AcceptSuggestion']>();
    expectTypeOf<Tasks.DismissSuggestion>().toEqualTypeOf<Schemas['DismissSuggestion']>();
    expectTypeOf<Tasks.SetVisibility>().toEqualTypeOf<Schemas['SetVisibility']>();
    expectTypeOf<Tasks.EditDescription>().toEqualTypeOf<Schemas['EditDescription']>();
    expectTypeOf<Tasks.NewRelation>().toEqualTypeOf<Schemas['NewRelation']>();
    expectTypeOf<Tasks.Relation>().toEqualTypeOf<Schemas['Relation']>();
    expectTypeOf<Tasks.FieldDefDto>().toEqualTypeOf<Schemas['FieldDefDto']>();
    expectTypeOf<Tasks.TaskType>().toEqualTypeOf<Schemas['TaskType']>();
    expectTypeOf<Tasks.BatchUpdateItem>().toEqualTypeOf<Schemas['BatchUpdateItem']>();
    expectTypeOf<Tasks.BatchUpdate>().toEqualTypeOf<Schemas['BatchUpdate']>();
    expectTypeOf<Tasks.BatchUpdateResult>().toEqualTypeOf<Schemas['BatchUpdateResult']>();
    expectTypeOf<Tasks.Scalar>().toEqualTypeOf<Schemas['Scalar']>();
    expectTypeOf<Tasks.QueryValue>().toEqualTypeOf<Schemas['QueryValue']>();
    expectTypeOf<Tasks.Condition>().toEqualTypeOf<Schemas['Condition']>();
    expectTypeOf<Tasks.Filter>().toEqualTypeOf<Schemas['Filter']>();
    expectTypeOf<Tasks.SortKey>().toEqualTypeOf<Schemas['SortKey']>();
    expectTypeOf<Tasks.GroupKey>().toEqualTypeOf<Schemas['GroupKey']>();
    expectTypeOf<Tasks.GroupBy>().toEqualTypeOf<Schemas['GroupBy']>();
    expectTypeOf<Tasks.QueryRequest>().toEqualTypeOf<Schemas['QueryRequest']>();
    expectTypeOf<Tasks.TaskViewLayout>().toEqualTypeOf<Schemas['TaskViewLayout']>();
    expectTypeOf<Tasks.BuiltInView>().toEqualTypeOf<Schemas['BuiltInView']>();
    expectTypeOf<Tasks.QueryOp>().toEqualTypeOf<Schemas['Op']>();
    expectTypeOf<Tasks.TaskQueryRequest>().toEqualTypeOf<Partial<Schemas['TasksQueryBody']>>();
    expectTypeOf<Tasks.TaskGroup>().toEqualTypeOf<Schemas['Group_TaskSummary']>();
    expectTypeOf<Tasks.GroupedPage>().toEqualTypeOf<Schemas['GroupedPage_TaskSummary']>();
    expectTypeOf<Tasks.TaskPage>().toEqualTypeOf<Schemas['QueryResult_TaskSummary']>();
    expectTypeOf<Tasks.FlatPage>().toEqualTypeOf<Schemas['Page_TaskSummary']>();
  });

  it('uses generated bodies for every correctly documented command', () => {
    expectTypeOf<Tasks.TaskPatch>().toEqualTypeOf<Schemas['TaskPatch']>();
    expectTypeOf<Tasks.MoveTask>().toEqualTypeOf<Schemas['MoveTask']>();
    expectTypeOf<Tasks.AcceptSuggestion>().toEqualTypeOf<Schemas['AcceptSuggestion']>();
    expectTypeOf<Tasks.DismissSuggestion>().toEqualTypeOf<Schemas['DismissSuggestion']>();
    expectTypeOf<Tasks.SetVisibility>().toEqualTypeOf<Schemas['SetVisibility']>();
    expectTypeOf<Tasks.EditDescription>().toEqualTypeOf<Schemas['EditDescription']>();
    expectTypeOf<Tasks.NewRelation>().toEqualTypeOf<Schemas['NewRelation']>();
    expectTypeOf<Tasks.BatchUpdate>().toEqualTypeOf<Schemas['BatchUpdate']>();
    expectTypeOf<Tasks.TasksQueryBody>().toEqualTypeOf<Schemas['TasksQueryBody']>();
    type Query = paths['/api/v1/tasks:query']['post'];
    expectTypeOf<Tasks.TasksQueryBody>().toEqualTypeOf<
      Query['requestBody']['content']['application/json']
    >();
    expectTypeOf<Tasks.TaskPage>().toEqualTypeOf<
      Query['responses'][200]['content']['application/json']
    >();
  });

  it('keeps the generated create body faithful to Rust JSON fields and defaults', () => {
    expectTypeOf<Pick<Tasks.CreateTask, 'title'>>().toEqualTypeOf<{ title: string }>();
    const fields = {
      title: 'Review the fictional demo',
      type: 'dev',
      mode: 'create',
      status: 'todo',
      cancel_reason: null,
      priority: 'high',
      assignee_id: null,
      labels: [],
      due_date: null,
      project: null,
      parent: null,
      description_md: null,
      custom: {},
      visibility: 'org',
      principals: [],
      source: null,
      assignee_hint: null,
      confidence: null,
      ai_provenance: null,
      idempotency_key: null,
    } satisfies Tasks.CreateTask;
    const rust = readFileSync(
      new URL('../../../../crates/modules/tasks/api/src/dto.rs', import.meta.url),
      'utf8',
    );
    const body = rust.split('pub struct CreateTask {')[1]?.split('\n}')[0] ?? '';
    const names = [...body.matchAll(/pub (\w+):/g)].map((match) =>
      match[1] === 'type_key' ? 'type' : match[1],
    );
    expect(Object.keys(fields).sort()).toEqual(names.sort());
    // The generator requires properties with defaults; Rust permits omitting `type`.
    const minimal = { title: fields.title } satisfies Omit<Tasks.CreateTask, 'type'>;
    expect(minimal).toEqual({ title: fields.title });
  });

  it('keeps the description conflict extensions tied to the generated Task', () => {
    expectTypeOf<Tasks.DescriptionConflict>().toEqualTypeOf<{
      current: Schemas['Task'];
      theirs: string;
      mine: string;
      merged_with_markers?: string | null;
    }>();
  });

  it('uses the generated Tasks schemas for the public create and update bodies', () => {
    type Create = paths['/api/v1/tasks']['post'];
    type Update = paths['/api/v1/tasks/{key}']['patch'];
    expectTypeOf<Tasks.CreateTask>().toEqualTypeOf<
      Create['requestBody']['content']['application/json']
    >();
    expectTypeOf<Tasks.UpdateTask>().toEqualTypeOf<
      Update['requestBody']['content']['application/merge-patch+json']
    >();
    type Operation = {
      requestBody: { content: Record<string, { schema: { $ref: string } }> };
    };
    const doc = JSON.parse(
      readFileSync(new URL('../../../../crates/apps/server/openapi.json', import.meta.url), 'utf8'),
    ) as { paths: Record<string, Record<string, Operation>> };
    expect(
      doc.paths['/api/v1/tasks']?.post?.requestBody.content['application/json']?.schema.$ref,
    ).toBe('#/components/schemas/CreateTask');
    expect(
      doc.paths['/api/v1/tasks/{key}']?.patch?.requestBody.content['application/merge-patch+json']
        ?.schema.$ref,
    ).toBe('#/components/schemas/UpdateTask');
  });
});
