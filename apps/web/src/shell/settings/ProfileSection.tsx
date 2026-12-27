import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import type { Me } from '@wrapt/api-client/platform';
import {
  Button,
  Input,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { useId, useState, type SyntheticEvent } from 'react';
import { appLocation } from '@/boot/location';
import { invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import { setupInstanceQuery } from '@/shell/setup/queries';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { SectionFrame } from './SectionFrame';
import {
  NAME_MESSAGE,
  isProfileManaged,
  profileFieldErrors,
  updateMe,
  type MeUpdate,
  type ProfileFieldErrors,
} from './profile-api';
import { meQuery } from './queries';

function initials(name: string): string {
  return name
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((part) => part.charAt(0).toUpperCase())
    .join('');
}

const NAME_MAX = 100;

function omit(errors: ProfileFieldErrors, key: keyof ProfileFieldErrors): ProfileFieldErrors {
  return key === 'name'
    ? errors.timezone === undefined
      ? {}
      : { timezone: errors.timezone }
    : errors.name === undefined
      ? {}
      : { name: errors.name };
}

/** UTC, the browser's zone, the saved zone, then every zone the browser knows, once each. */
function zoneChoices(current: string): string[] {
  const supported =
    (Intl as { supportedValuesOf?: (key: string) => string[] }).supportedValuesOf?.('timeZone') ??
    [];
  let viewer = 'UTC';
  try {
    viewer = Intl.DateTimeFormat().resolvedOptions().timeZone;
  } catch {
    // The default stays UTC.
  }
  return [...new Set<string>(['UTC', viewer, current, ...supported])];
}

/**
 * The local owner's name and time zone as fields (the rest stays read only). Save sends only the
 * changed members; on success the page reloads, because bootstrap carries the name and zone for
 * the account menu, Home and dates and is read once per page.
 */
function LocalProfileEdit({ me }: { me: Me }) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const ids = useId();
  const saved = me.user;
  const [name, setName] = useState(saved.display_name);
  const [zone, setZone] = useState(saved.timezone);
  const [errors, setErrors] = useState<ProfileFieldErrors>({});
  const [failed, setFailed] = useState(false);
  const save = useMutation({
    mutationFn: guardedMutationFn((body: MeUpdate) => updateMe(api, body)),
    retry: false,
    // Here, not in `mutate`'s callbacks: those stop once the person has left the page, and the
    // reload must still happen so the menu, Home and dates show the new name and zone.
    onSuccess: (updated) => {
      queryClient.setQueryData(meQuery(api).queryKey, updated);
      appLocation().reload();
    },
  });

  const trimmed = name.trim();
  const changed = trimmed !== saved.display_name || zone !== saved.timezone;

  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (!changed || save.isPending) return;
    setFailed(false);
    if (trimmed === '' || trimmed.length > NAME_MAX) {
      setErrors({ name: NAME_MESSAGE });
      return;
    }
    setErrors({});
    const body: MeUpdate = {};
    if (trimmed !== saved.display_name) body.display_name = trimmed;
    if (zone !== saved.timezone) body.timezone = zone;
    save.mutate(body, {
      onError: (error) => {
        if (isProfileManaged(error)) {
          void invalidateQueries({ queryKey: setupInstanceQuery(api).queryKey });
          return;
        }
        const fields = profileFieldErrors(error);
        if (fields.name !== undefined || fields.timezone !== undefined) setErrors(fields);
        else setFailed(true);
      },
    });
  };

  return (
    <form
      onSubmit={submit}
      noValidate
      className="flex flex-col items-start gap-4"
      aria-label="Edit your profile"
    >
      <div className="flex items-start gap-4">
        <ProfileAvatar name={saved.display_name} url={saved.avatar_url} />
        <dl className="grid grid-cols-[max-content_1fr] items-start gap-x-6 gap-y-2 text-md">
          <dt className="pt-1 text-fg-2">
            <label htmlFor={`${ids}-name`}>Name</label>
          </dt>
          <dd>
            <Input
              id={`${ids}-name`}
              value={name}
              maxLength={NAME_MAX}
              aria-invalid={errors.name !== undefined}
              aria-describedby={errors.name === undefined ? undefined : `${ids}-name-error`}
              onChange={(event) => {
                setName(event.target.value);
                setErrors((old) => omit(old, 'name'));
              }}
            />
            {errors.name !== undefined && (
              <p id={`${ids}-name-error`} role="alert" className="mt-1 text-sm text-bad-ink">
                {errors.name}
              </p>
            )}
          </dd>
          <dt className="text-fg-2">Handle</dt>
          <dd>{saved.handle}</dd>
          <dt className="text-fg-2">Email</dt>
          <dd>{saved.email}</dd>
          <dt className="pt-1 text-fg-2">Time zone</dt>
          <dd>
            <Select
              value={zone}
              onValueChange={(value) => {
                if (value === null) return;
                setZone(value);
                setErrors((old) => omit(old, 'timezone'));
              }}
            >
              <SelectTrigger aria-label="Time zone" aria-invalid={errors.timezone !== undefined}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {zoneChoices(saved.timezone).map((z) => (
                  <SelectItem key={z} value={z}>
                    {z}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {errors.timezone !== undefined && (
              <p role="alert" className="mt-1 text-sm text-bad-ink">
                {errors.timezone}
              </p>
            )}
          </dd>
          <dt className="text-fg-2">Role</dt>
          <dd className="capitalize">{me.role}</dd>
        </dl>
      </div>
      <Button type="submit" variant="primary" size="sm" disabled={!changed || save.isPending}>
        Save
      </Button>
      {failed && (
        <p role="alert" className="text-sm text-bad-ink">
          Couldn&apos;t save your profile. Try again.
        </p>
      )}
    </form>
  );
}

function ProfileAvatar({ name, url }: { name: string; url: string | null }) {
  return url ? (
    <img src={url} alt="" className="size-12 rounded-full border border-line" />
  ) : (
    <span
      aria-hidden="true"
      className="inline-flex size-12 items-center justify-center rounded-full border border-line bg-sunken text-lg font-medium text-fg-2"
    >
      {initials(name)}
    </span>
  );
}

/** SHL-FR-80: who you are, from `GET /api/v1/me`; the local owner can edit name and time zone. */
export function ProfileSection() {
  const { api, user } = useShellServices();
  const query = useQuery(meQuery(api));
  // Only an admin can read the instance view, and the local owner is one.
  const instance = useQuery({ ...setupInstanceQuery(api), enabled: user.role === 'admin' });
  const local = instance.data?.local_mode === true;
  const deciding = user.role === 'admin' && instance.isPending;
  return (
    <SectionFrame
      title="Profile"
      lead={
        deciding ? undefined : local ? (
          <>
            This Wrapt has no account yet, so you are signed in on this computer as the owner.{' '}
            <Link
              to="/settings/$section"
              params={{ section: 'account' }}
              className="text-accent-ink underline underline-offset-2"
            >
              Create your account
            </Link>{' '}
            to set your e-mail and a password.
          </>
        ) : (
          'Your name, handle and time zone come from your Google Workspace account. Ask an admin to change them.'
        )
      }
    >
      {query.isPending && <LoadingState label="Loading your profile" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load your profile"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {query.data && local && user.role === 'admin' && <LocalProfileEdit me={query.data} />}
      {query.data && !(local && user.role === 'admin') && (
        <div className="flex items-start gap-4">
          <ProfileAvatar name={query.data.user.display_name} url={query.data.user.avatar_url} />
          <dl className="grid grid-cols-[max-content_1fr] gap-x-6 gap-y-2 text-md">
            <dt className="text-fg-2">Name</dt>
            <dd>{query.data.user.display_name}</dd>
            <dt className="text-fg-2">Handle</dt>
            <dd>{query.data.user.handle}</dd>
            <dt className="text-fg-2">Email</dt>
            <dd>{query.data.user.email}</dd>
            <dt className="text-fg-2">Time zone</dt>
            <dd>{query.data.user.timezone}</dd>
            <dt className="text-fg-2">Role</dt>
            <dd className="capitalize">{query.data.role}</dd>
          </dl>
        </div>
      )}
    </SectionFrame>
  );
}
