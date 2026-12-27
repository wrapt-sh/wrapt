import type { AnalyticsProperty, CreatedProperty, PropertyKind } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useId, useState } from 'react';
import { firstError } from '../errors';
import { Field } from '../components/parts';
import { Choice } from '../components/parts';
import { createProperty } from './api';
import { blankHost, HostsEditor, hostsBody, ZoneList, type HostRow } from './editors';
import { Problems, SecretBox, useWrite } from './parts';

const KINDS: { value: PropertyKind; label: string }[] = [
  { value: 'web', label: 'Web' },
  { value: 'app', label: 'App' },
  { value: 'server', label: 'Server' },
];

const slugOf = (name: string): string =>
  name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 63);

/** The existing namespaces, in first-seen order. */
export const namespacesOf = (properties: readonly AnalyticsProperty[]): string[] => [
  ...new Set(properties.map((p) => p.namespace)),
];

function CreateForm({
  properties,
  onClose,
  onCreated,
}: {
  properties: readonly AnalyticsProperty[];
  onClose: () => void;
  onCreated: (slug: string) => void;
}) {
  const id = useId();
  const namespaces = namespacesOf(properties);
  // Review M3: a site and its app share one namespace (ADR-0062), so the only existing one is the default.
  const [namespace, setNamespace] = useState(namespaces.length === 1 ? (namespaces[0] ?? '') : '');
  const [name, setName] = useState('');
  const [slug, setSlug] = useState('');
  const [slugTouched, setSlugTouched] = useState(false);
  const [kind, setKind] = useState<PropertyKind>('web');
  const [timezone, setTimezone] = useState('UTC');
  const [hosts, setHosts] = useState<HostRow[]>(() => [blankHost()]);
  const [local, setLocal] = useState<Map<string, string>>(new Map());
  const [created, setCreated] = useState<CreatedProperty>();

  const save = useWrite(createProperty, (result) => {
    setCreated(result);
    onCreated(result.property.slug);
  });
  const fields = new Map([...local, ...(save.problem?.fields ?? [])]);

  const submit = (): void => {
    const errors = new Map<string, string>();
    if (name.trim() === '') errors.set('/name', 'Add a name.');
    if (slug === '') errors.set('/slug', 'Add a slug.');
    else if (!/^[a-z0-9-]{1,63}$/.test(slug))
      errors.set('/slug', 'Use lower-case letters, digits and hyphens.');
    setLocal(errors);
    if (errors.size > 0) return;
    save.run({
      slug,
      name: name.trim(),
      kind,
      ...(namespace.trim() === '' ? {} : { namespace: namespace.trim() }),
      timezone: timezone.trim() === '' ? 'UTC' : timezone.trim(),
      hosts: hostsBody(hosts),
    });
  };

  if (created) {
    return (
      <>
        <DialogHeader>
          <DialogTitle className="text-[16px]">{created.property.name} created</DialogTitle>
          <DialogDescription className="text-sm text-fg-3">
            The first server write key, {created.write_key.label}.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <SecretBox secret={created.write_key.secret} label={created.write_key.label} />
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="primary" onClick={onClose}>
            Done
          </Button>
        </DialogFooter>
      </>
    );
  }

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
    >
      <DialogHeader>
        <DialogTitle className="text-[16px]">New property</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          A site, an app or a server that sends events.
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        <Field label="Name" id={`${id}-name`} error={firstError(fields, '/name')}>
          <Input
            id={`${id}-name`}
            value={name}
            aria-invalid={fields.has('/name') || undefined}
            placeholder="Acme site"
            onChange={(e) => {
              setName(e.target.value);
              if (!slugTouched) setSlug(slugOf(e.target.value));
            }}
          />
        </Field>
        <Field label="Slug" id={`${id}-slug`} error={firstError(fields, '/slug')}>
          <Input
            id={`${id}-slug`}
            className="font-mono"
            value={slug}
            aria-invalid={fields.has('/slug') || undefined}
            placeholder="acme-site"
            onChange={(e) => {
              setSlug(e.target.value);
              setSlugTouched(true);
            }}
          />
        </Field>
        <Field label="Kind" id={`${id}-kind`} error={firstError(fields, '/kind')}>
          <Choice label="Kind" value={kind} options={KINDS} onChange={setKind} />
        </Field>
        <Field
          label="Namespace"
          id={`${id}-namespace`}
          error={firstError(fields, '/namespace')}
          hint="A site and its app share one namespace, so one person is one person."
        >
          <Input
            id={`${id}-namespace`}
            className="font-mono"
            list={`${id}-namespaces`}
            value={namespace}
            aria-invalid={fields.has('/namespace') || undefined}
            placeholder={slug || 'acme'}
            onChange={(e) => {
              setNamespace(e.target.value);
            }}
          />
          <datalist id={`${id}-namespaces`}>
            {namespaces.map((n) => (
              <option key={n} value={n} />
            ))}
          </datalist>
        </Field>
        <Field label="Time zone" id={`${id}-timezone`} error={firstError(fields, '/timezone')}>
          <Input
            id={`${id}-timezone`}
            list={`${id}-zones`}
            value={timezone}
            aria-invalid={fields.has('/timezone') || undefined}
            onChange={(e) => {
              setTimezone(e.target.value);
            }}
          />
          <ZoneList id={`${id}-zones`} />
        </Field>
        <fieldset className="flex min-w-0 flex-col gap-2">
          <legend className="mb-1 text-sm font-medium text-fg-2">Hosts</legend>
          <HostsEditor rows={hosts} onChange={setHosts} errors={fields} />
        </fieldset>
        <Problems problem={save.problem} />
        {[...fields]
          .filter(([p]) => !/^\/(name|slug|kind|namespace|timezone|hosts)(\/|$)/.test(p))
          .map(([p, text]) => (
            <p key={p} role="alert" className="text-sm text-bad-ink">
              {text}
            </p>
          ))}
      </DialogBody>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" disabled={save.busy}>
          Create property
        </Button>
      </DialogFooter>
    </form>
  );
}

export function CreatePropertyDialog({
  open,
  properties,
  onClose,
  onCreated,
}: {
  open: boolean;
  properties: readonly AnalyticsProperty[];
  onClose: () => void;
  onCreated: (slug: string) => void;
}) {
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <CreateForm properties={properties} onClose={onClose} onCreated={onCreated} />
      </DialogContent>
    </Dialog>
  );
}
