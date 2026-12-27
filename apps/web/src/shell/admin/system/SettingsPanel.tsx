import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { PersonName } from '@/shell/sdk';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { systemQuery, type Setting } from './api';
import { DataRow, date, Panel, Status, Table, type SystemSearch } from './shared';
import { SettingDrawer } from './SettingDrawer';

export function settingSummary(value: unknown): string {
  const summary = value === undefined ? '—' : JSON.stringify(value);
  return summary.length > 90 ? `${summary.slice(0, 87)}…` : summary;
}
export function effectiveSummary(setting: Setting): string {
  if (
    setting.kind === 'gate' &&
    typeof setting.effective === 'object' &&
    setting.effective !== null
  ) {
    const gate = setting.effective as Record<string, unknown>;
    return gate['all'] === true
      ? 'Everyone'
      : `${String(typeof gate['percentage'] === 'number' ? gate['percentage'] : 0)}% · ${String(Array.isArray(gate['users']) ? gate['users'].length : 0)} users · ${String(Array.isArray(gate['groups']) ? gate['groups'].length : 0)} groups`;
  }
  return settingSummary(setting.effective);
}

export function SettingsPanel({ search, onChange }: SystemSearch) {
  const { api } = useShellServices();
  const query = useQuery(systemQuery(api, '/api/v1/admin/settings'));
  return (
    <div className="flex flex-col gap-4">
      <p className="text-sm text-fg-2">
        Settings remain available during read-only maintenance. Changes need a recent sign-in.
      </p>
      {query.isPending ? (
        <LoadingState label="Loading settings" />
      ) : query.isError ? (
        <ErrorState
          title="Couldn't load settings"
          onRetry={() => {
            void query.refetch();
          }}
        />
      ) : !query.data.items.length ? (
        <EmptyState title="No runtime settings" />
      ) : (
        <Panel title="Runtime settings">
          <Table
            label="Runtime settings"
            columns={[
              'Key',
              'Owner',
              'Kind',
              'Effective value',
              'Version',
              'Changed by',
              'Changed at',
            ]}
          >
            {query.data.items.map((setting) => (
              <DataRow
                key={setting.key}
                onOpen={() => {
                  onChange({ setting: setting.key });
                }}
              >
                <td>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      onChange({ setting: setting.key });
                    }}
                  >
                    {setting.key}
                  </Button>
                  {setting.invalid && <Status value="invalid" />}
                </td>
                <td>{setting.owner}</td>
                <td>
                  <Status value={setting.kind} />
                </td>
                <td className="max-w-72 truncate font-mono text-sm">{effectiveSummary(setting)}</td>
                <td>{setting.version}</td>
                <td>
                  {setting.updated_by ? <PersonName userId={setting.updated_by.user_id} /> : '—'}
                </td>
                <td className="whitespace-nowrap text-sm text-fg-2">{date(setting.updated_at)}</td>
              </DataRow>
            ))}
          </Table>
        </Panel>
      )}
      {search.setting && (
        <SettingDrawer
          key={search.setting}
          settingKey={search.setting}
          onClose={() => {
            onChange({ setting: undefined });
          }}
        />
      )}
    </div>
  );
}
