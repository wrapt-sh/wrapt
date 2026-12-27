import { ApiError } from '@wrapt/api-client/query';
import { Button, Input, Switch, Textarea } from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Suspense, useState } from 'react';
import { useWriteState } from '@/data/write-guard';
import { PeoplePicker, PersonName } from '@/shell/sdk';
import { useShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { isStepUpRequired } from '@/shell/auth/StepUp';
import { writeErrorMessage } from '@/shell/states/write-error';
import { patchSetting, systemQuery, type Setting } from './api';
import { Choice, Facts, Field, JsonBlock, SystemDrawer, useSystemAction } from './shared';

function record(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}
function strings(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((entry): entry is string => typeof entry === 'string')
    : [];
}

function SettingValue({ setting, value }: { setting: Setting; value: unknown }) {
  if (setting.kind !== 'gate' || value === null) return <JsonBlock value={value} />;
  const gate = record(value);
  return (
    <div className="flex flex-col gap-1">
      <span>
        {gate['all'] === true
          ? 'Everyone'
          : `${String(typeof gate['percentage'] === 'number' ? gate['percentage'] : 0)}% rollout`}
      </span>
      <span>{strings(gate['groups']).length} groups</span>
      {strings(gate['users']).map((id) => (
        <PersonName key={id} userId={id} />
      ))}
    </div>
  );
}

function SettingEditor({ setting, reload }: { setting: Setting; reload: () => Promise<unknown> }) {
  const { api } = useShellServices();
  const client = useQueryClient();
  const action = useSystemAction('Setting saved', true);
  const write = useWriteState({ maintenanceExempt: true });
  const effective = setting.effective;
  const gate = record(effective);
  const [all, setAll] = useState(gate['all'] === true);
  const [percentage, setPercentage] = useState(
    String(typeof gate['percentage'] === 'number' ? gate['percentage'] : 0),
  );
  const [users, setUsers] = useState(strings(gate['users']));
  const [groups, setGroups] = useState(strings(gate['groups']).join('\n'));
  const [boolean, setBoolean] = useState(effective === true);
  const [text, setText] = useState(
    setting.schema['type'] === 'number' || setting.schema['type'] === 'integer'
      ? String(effective)
      : JSON.stringify(effective, null, 2),
  );
  const [selection, setSelection] = useState(typeof effective === 'string' ? effective : '');
  const [validation, setValidation] = useState('');
  const [reloading, setReloading] = useState(false);
  const conflict = action.error instanceof ApiError && action.error.status === 412;
  const schema = setting.schema;
  const enums = strings(schema['enum']);
  const number = schema['type'] === 'number' || schema['type'] === 'integer';
  const submit = (reset: boolean) => {
    let value: unknown = null;
    setValidation('');
    if (!reset) {
      if (setting.kind === 'gate') {
        const p = Number(percentage),
          ids = groups.split(/[\s,]+/).filter(Boolean);
        if (!percentage.trim() || !Number.isInteger(p) || p < 0 || p > 100) {
          setValidation('Percentage must be between 0 and 100.');
          return;
        }
        if (ids.some((id) => !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(id))) {
          setValidation('Enter group UUIDs, one per line.');
          return;
        }
        value = { all, percentage: p, users, groups: ids };
      } else if (schema['type'] === 'boolean') value = boolean;
      else if (enums.length) value = selection;
      else if (number) {
        const n = Number(text);
        if (
          !text.trim() ||
          !Number.isFinite(n) ||
          (schema['type'] === 'integer' && !Number.isInteger(n))
        ) {
          setValidation('Enter a valid number.');
          return;
        }
        value = n;
      } else {
        try {
          value = JSON.parse(text) as unknown;
        } catch {
          setValidation('Enter valid JSON.');
          return;
        }
      }
    }
    action.perform(
      (key) => patchSetting(api, setting, value, key),
      (updated) => {
        client.setQueryData(
          systemQuery(api, '/api/v1/admin/settings/{key}', { key: setting.key }).queryKey,
          updated,
        );
        client.setQueryData(
          systemQuery(api, '/api/v1/admin/settings').queryKey,
          (old: { items: Setting[] } | undefined) =>
            old
              ? { items: old.items.map((item) => (item.key === updated.key ? updated : item)) }
              : old,
        );
        if (updated.key === 'system.maintenance') {
          const maintenance = record(updated.effective);
          maintenanceStore.getState().setMaintenance({
            read_only: maintenance['read_only'] === true,
            ...(typeof maintenance['message'] === 'string'
              ? { message: maintenance['message'] }
              : {}),
          });
        }
      },
    );
  };
  return (
    <>
      {setting.kind === 'gate' ? (
        <div className="flex flex-col gap-4">
          <Field label="Everyone">
            {(id) => (
              <Switch id={id} checked={all} disabled={action.disabled} onCheckedChange={setAll} />
            )}
          </Field>
          <Field label="Percentage">
            {(id) => (
              <Input
                id={id}
                type="number"
                min={0}
                max={100}
                step={1}
                value={percentage}
                disabled={action.disabled}
                onChange={(e) => {
                  setPercentage(e.target.value);
                }}
              />
            )}
          </Field>
          <Suspense fallback={<LoadingState label="Loading people picker" />}>
            <PeoplePicker
              multiple
              label="Users"
              value={users}
              onChange={setUsers}
              disabled={action.disabled}
            />
          </Suspense>
          <Field label="Groups">
            {(id) => (
              <Textarea
                id={id}
                value={groups}
                disabled={action.disabled}
                placeholder="Group UUIDs, one per line"
                onChange={(e) => {
                  setGroups(e.target.value);
                }}
              />
            )}
          </Field>
          <p className="text-sm text-fg-2">
            Enter group UUIDs, one per line. Group directory administration is not available here.
          </p>
        </div>
      ) : schema['type'] === 'boolean' ? (
        <Field label="Setting value">
          {(id) => (
            <Switch
              id={id}
              checked={boolean}
              disabled={action.disabled}
              onCheckedChange={setBoolean}
            />
          )}
        </Field>
      ) : enums.length ? (
        <Choice
          label="Setting value"
          value={selection}
          items={enums.map((value) => ({ value, label: value }))}
          disabled={action.disabled}
          onChange={setSelection}
        />
      ) : (
        <Field label="Setting value">
          {(id) =>
            number ? (
              <Input
                id={id}
                type="number"
                step={schema['type'] === 'integer' ? 1 : 'any'}
                value={text}
                disabled={action.disabled}
                onChange={(e) => {
                  setText(e.target.value);
                }}
              />
            ) : (
              <Textarea
                id={id}
                value={text}
                disabled={action.disabled}
                onChange={(e) => {
                  setText(e.target.value);
                }}
                className="min-h-32 font-mono text-sm"
              />
            )
          }
        </Field>
      )}
      {validation && (
        <p role="alert" className="text-sm text-bad-ink">
          {validation}
        </p>
      )}
      {write.disabled && (
        <p role="status" className="text-sm text-fg-2">
          {write.label}: changes are disabled until it is over.
        </p>
      )}
      {action.stepUp.prompt}
      {conflict ? (
        <div role="alert" className="flex items-center gap-2 text-md">
          <span>Changed by someone else</span>
          <Button
            size="sm"
            disabled={reloading}
            onClick={() => {
              setReloading(true);
              void reload()
                .then(() => {
                  action.reset();
                })
                .finally(() => {
                  setReloading(false);
                });
            }}
          >
            Reload
          </Button>
        </div>
      ) : (
        action.isError &&
        !isStepUpRequired(action.error) && (
          <p role="alert" className="text-sm text-bad-ink">
            {writeErrorMessage(action.error, 'save the setting')}
          </p>
        )
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          variant="primary"
          disabled={action.disabled || conflict || reloading}
          onClick={() => {
            submit(false);
          }}
        >
          {action.isPending ? 'Saving…' : 'Save'}
        </Button>
        <Button
          disabled={action.disabled || conflict || reloading}
          onClick={() => {
            submit(true);
          }}
        >
          Reset to default
        </Button>
        <a
          href="/admin/audit?category=security&action=settings.value.*"
          className="text-sm text-accent hover:underline"
        >
          History
        </a>
      </div>
    </>
  );
}

export function SettingDrawer({
  settingKey,
  onClose,
}: {
  settingKey: string;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const query = useQuery(systemQuery(api, '/api/v1/admin/settings/{key}', { key: settingKey }));
  return (
    <SystemDrawer title={settingKey} onClose={onClose} maintenanceExempt>
      {query.isPending ? (
        <LoadingState label="Loading setting" />
      ) : query.isError ? (
        <ErrorState
          title="Couldn't load setting"
          onRetry={() => {
            void query.refetch();
          }}
        />
      ) : (
        <>
          <p className="text-md text-fg-2">{query.data.description}</p>
          {query.data.invalid && (
            <p role="status" className="text-sm text-bad-ink">
              The stored value is invalid. The default is in effect.
            </p>
          )}
          <Facts
            items={['default', 'value', 'effective'].map((key) => [
              key.charAt(0).toUpperCase() + key.slice(1),
              <SettingValue
                setting={query.data}
                value={query.data[key as 'default' | 'value' | 'effective']}
              />,
            ])}
          />
          <SettingEditor
            key={query.data.version}
            setting={query.data}
            reload={() => query.refetch({ throwOnError: false })}
          />
        </>
      )}
    </SystemDrawer>
  );
}
