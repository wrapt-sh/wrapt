import { useQuery } from '@tanstack/react-query';
import { useShellServices } from '@/shell/services';
import { patchSetting, systemQuery } from '../system/api';
import { ActionFeedback, useSystemAction } from '../system/shared';
import { CheckRow } from './marketplace-ui';

/** The setting behind the daily check. The server reads it each time the check is due. */
const dailyCheckQuery = (api: Parameters<typeof systemQuery>[0]) =>
  systemQuery(api, '/api/v1/admin/settings/{key}', { key: 'plugins.check_updates' });

/** Whether the server looks for new versions by itself; undefined until that is known. */
export function useDailyCheck(): boolean | undefined {
  const { api } = useShellServices();
  const setting = useQuery(dailyCheckQuery(api)).data;
  return setting === undefined ? undefined : setting.effective === true;
}

/** The switch of the daily check, with what it contacts. */
export function DailyCheck() {
  const { api } = useShellServices();
  const setting = useQuery(dailyCheckQuery(api)).data;
  const action = useSystemAction('Setting saved');
  if (!setting) return null;
  return (
    <div className="flex flex-col gap-1 p-3.5">
      <CheckRow
        checked={setting.effective === true}
        disabled={action.disabled}
        onChange={(on) => {
          action.perform((key) => patchSetting(api, setting, on, key));
        }}
      >
        Look for new versions once a day
      </CheckRow>
      <p className="text-md text-fg-3">
        Wrapt then reads the list of each marketplace above from its address. It does not send what
        you have installed, and it updates nothing by itself.
      </p>
      <ActionFeedback action={action} verb="save the setting" />
    </div>
  );
}
