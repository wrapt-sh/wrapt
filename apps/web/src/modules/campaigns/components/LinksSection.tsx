import { toApiError } from '@wrapt/api-client/query';
import { Button, Icon, Input } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Copy, Plus } from 'lucide-react';
import { useEffect, useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { archiveLink, createLink, linksQuery, moduleCodeOf, patchCampaign, utmQuery } from '../api';
import { ERROR_MESSAGE } from '../model';
import {
  isHttpUrl,
  LINK_KIND_LABEL,
  linkWarningText,
  MEDIUMS,
  shortLink,
  utmValue,
} from '../page-model';
import {
  LINK_KINDS,
  type Campaign,
  type CampaignLink,
  type LinkKind,
  type TrackedLink,
} from '../types';
import { actionErrorText } from './action-error';
import { SELECT_CLASS } from './ListControls';
import { TablePanel, TD, TH } from './ListParts';

const SOURCES = ['linkedin', 'newsletter', 'blog', 'reddit', 'event', 'x', 'email'];
const LABEL = 'text-sm font-medium text-fg-2';
const MONO = 'font-mono text-[11.5px]';
const TAG_KIND =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-[12px] whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/**
 * The value after `ms` of stillness: the preview request waits for the typing to pause. The
 * value is compared by its JSON, so a new object with the same content does not restart the wait.
 */
function useDebounced<T>(value: T, ms: number): T {
  const [out, setOut] = useState(value);
  const same = JSON.stringify(value);
  useEffect(() => {
    const timer = setTimeout(() => {
      setOut(value);
    }, ms);
    return () => {
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `same` stands for `value`
  }, [same, ms]);
  return out;
}

/**
 * The UTM builder (mockup `.cp-ub`): destination, source, medium, placement and an optional
 * partner ref. `utm_campaign` is the campaign slug and `utm_content` the link's code, which the
 * server assigns, so neither is an input. The live URL preview is the server's builder.
 */
function LinkBuilder({ campaign }: { campaign: Campaign }) {
  const id = useId();
  const [destination, setDestination] = useState('');
  const [source, setSource] = useState('');
  const [medium, setMedium] = useState<string>(MEDIUMS[0]);
  const [placement, setPlacement] = useState('');
  const [partner, setPartner] = useState('');
  const [problem, setProblem] = useState<string>();
  const [warnings, setWarnings] = useState<string[]>([]);

  const ready = isHttpUrl(destination) && utmValue(source) !== '';
  const request = useDebounced(
    ready
      ? {
          destination_url: destination,
          slug: campaign.slug,
          source: utmValue(source),
          medium,
        }
      : undefined,
    250,
  );
  const preview = useQuery({
    ...utmQuery(request ?? { destination_url: '', source: '', medium: '' }),
    enabled: request !== undefined && ready,
  });

  const create = useMutation({
    mutationFn: () =>
      createLink(campaign.key, {
        destination_url: destination,
        utm_source: utmValue(source),
        utm_medium: medium,
        ...(placement.trim() === '' ? {} : { placement: placement.trim() }),
        ...(partner.trim() === '' ? {} : { partner_ref: partner.trim() }),
      }),
    onSuccess: (created) => {
      setWarnings(created.warnings);
      setPlacement('');
      setPartner('');
    },
    onError: (error) => {
      const e = toApiError(error);
      if (e.status === 403) notify({ title: actionErrorText(error) });
      setWarnings([]);
      const code = moduleCodeOf(e);
      setProblem((code !== undefined ? ERROR_MESSAGE[code] : undefined) ?? actionErrorText(error));
    },
  });

  const submit = (): void => {
    setProblem(undefined);
    setWarnings([]);
    if (!isHttpUrl(destination)) {
      setProblem('Enter the destination as an http or https URL.');
      return;
    }
    if (utmValue(source) === '') {
      setProblem('Choose or type a source.');
      return;
    }
    create.mutate();
  };

  return (
    <form
      className="flex flex-col gap-2"
      aria-label="New tracked link"
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    >
      <div className="grid grid-cols-1 gap-2 min-[900px]:grid-cols-[2fr_1fr_1fr]">
        <div className="flex flex-col gap-[5px]">
          <label htmlFor={`${id}-dest`} className={LABEL}>
            Destination URL
          </label>
          <Input
            id={`${id}-dest`}
            type="url"
            value={destination}
            placeholder="https://acme.example/pricing"
            onChange={(event) => {
              setDestination(event.target.value);
            }}
          />
        </div>
        <div className="flex flex-col gap-[5px]">
          <label htmlFor={`${id}-source`} className={LABEL}>
            Source
          </label>
          <Input
            id={`${id}-source`}
            list={`${id}-sources`}
            value={source}
            placeholder="linkedin"
            onChange={(event) => {
              setSource(event.target.value);
            }}
          />
          <datalist id={`${id}-sources`}>
            {[...new Set([...campaign.channels.map(utmValue), ...SOURCES])]
              .filter((s) => s !== '')
              .map((s) => (
                <option key={s} value={s} />
              ))}
          </datalist>
        </div>
        <div className="flex flex-col gap-[5px]">
          <label htmlFor={`${id}-medium`} className={LABEL}>
            Medium
          </label>
          <select
            id={`${id}-medium`}
            className={SELECT_CLASS}
            value={medium}
            onChange={(event) => {
              setMedium(event.target.value);
            }}
          >
            {MEDIUMS.map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </select>
        </div>
      </div>
      <div className="grid grid-cols-1 gap-2 min-[900px]:grid-cols-[1fr_1fr_auto] min-[900px]:items-end">
        <div className="flex flex-col gap-[5px]">
          <label htmlFor={`${id}-place`} className={LABEL}>
            Placement
          </label>
          <Input
            id={`${id}-place`}
            value={placement}
            placeholder="Placement, e.g. ad-d"
            onChange={(event) => {
              setPlacement(event.target.value);
            }}
          />
        </div>
        <div className="flex flex-col gap-[5px]">
          <label htmlFor={`${id}-partner`} className={LABEL}>
            Partner ref (optional)
          </label>
          <Input
            id={`${id}-partner`}
            value={partner}
            placeholder="No partner"
            onChange={(event) => {
              setPartner(event.target.value);
            }}
          />
        </div>
        <Button type="submit" variant="primary" disabled={create.isPending}>
          <Icon icon={Plus} size={14} />
          Create link
        </Button>
      </div>
      <p
        role="status"
        aria-label="URL preview"
        className="rounded-[7px] border border-dashed border-line-2 bg-sunken px-2.5 py-2 font-mono text-[12px] break-all text-fg-2 select-all"
      >
        {ready && preview.data
          ? preview.data.url
          : 'Enter a destination, source and medium to preview the URL. utm_content is assigned when the link is created.'}
      </p>
      {problem ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {problem}
        </p>
      ) : null}
      {warnings.length > 0 ? (
        <div role="status" className="text-[12.5px] text-warn-ink">
          <ul aria-label="Link warnings" className="flex flex-col gap-1">
            {warnings.map((w) => (
              <li key={w}>{linkWarningText(w)}</li>
            ))}
          </ul>
        </div>
      ) : null}
    </form>
  );
}

function LinkRow({
  campaign,
  link,
  editable,
}: {
  campaign: Campaign;
  link: TrackedLink;
  editable: boolean;
}) {
  const archive = useMutation({
    mutationFn: () => archiveLink(campaign.key, link.code),
    onError: (error) => {
      notify({ title: actionErrorText(error) });
    },
  });
  const name = [link.placement, link.channel].find((v) => v !== '') ?? link.utm_source;
  const copy = (): void => {
    void navigator.clipboard
      .writeText(link.url)
      .then(() => {
        notify({ title: 'Link copied' });
      })
      .catch(() => {
        notify({ title: 'Could not copy the link' });
      });
  };
  return (
    <tr className="group/row" data-archived={link.archived ? '' : undefined}>
      <td className={`${TD} ${link.archived ? 'text-fg-3' : ''}`}>
        {name}
        {link.archived ? <span className="ml-1.5 text-fg-3">· archived</span> : null}
        <div className="text-[11.5px] text-fg-3">{link.destination_url}</div>
      </td>
      <td className={`${TD} ${MONO}`}>
        {link.utm_source} / {link.utm_medium}
      </td>
      <td className={`${TD} ${MONO}`}>
        {link.utm_content}
        <div className="text-fg-3">{shortLink(link.code)}</div>
      </td>
      <td className={`${TD} text-right whitespace-nowrap`}>
        <Button
          size="icon-sm"
          variant="ghost"
          aria-label={`Copy link ${link.code}`}
          title="Copy link"
          onClick={copy}
        >
          <Icon icon={Copy} size={14} />
        </Button>
        {editable && !link.archived ? (
          <Button
            size="sm"
            variant="ghost"
            disabled={archive.isPending}
            aria-label={`Archive link ${link.code}`}
            onClick={() => {
              archive.mutate();
            }}
          >
            Archive
          </Button>
        ) : null}
      </td>
    </tr>
  );
}

/** The tracked links: the slug note, the builder, and the table (Link, Source / medium, Code). */
export function TrackedLinks({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  const links = useQuery(linksQuery(campaign.key));
  const rows = links.data ?? [];
  // Until the links are read the page does not claim whether the slug is locked.
  const lock =
    links.data === undefined
      ? undefined
      : rows.length > 0
        ? 'locked: a link exists'
        : 'fixed at creation';
  return (
    <section aria-label="Tracked links" className="flex flex-col gap-2.5">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-[13px] font-semibold">Tracked links</h3>
        <span className="flex-1" />
        <span className="text-[12.5px] text-fg-3">
          utm_campaign is the campaign slug <span className="font-mono">{campaign.slug}</span>
          {lock === undefined ? '' : ` (${lock})`}; utm_content is the link&apos;s unique code
        </span>
      </div>
      {editable ? <LinkBuilder campaign={campaign} /> : null}
      <TablePanel>
        <table className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={TH}>Link</th>
              <th className={TH}>Source / medium</th>
              <th className={TH}>Code (utm_content) and short link</th>
              <th className={TH}>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {links.isPending ? (
              <tr>
                <td colSpan={4} className="px-4 py-6 text-center text-fg-3">
                  Loading links…
                </td>
              </tr>
            ) : links.isError ? (
              <tr>
                <td colSpan={4} className="px-4 py-6 text-center text-bad-ink">
                  <div role="alert">Could not load the links.</div>
                </td>
              </tr>
            ) : rows.length === 0 ? (
              <tr>
                <td colSpan={4} className="px-4 py-6 text-center text-fg-3">
                  No links yet.
                </td>
              </tr>
            ) : (
              rows.map((l) => (
                <LinkRow key={l.code} campaign={campaign} link={l} editable={editable} />
              ))
            )}
          </tbody>
        </table>
      </TablePanel>
    </section>
  );
}

/** Links and assets (URL, title, kind), changed with PATCH `links`: the whole list is sent. */
export function AssetLinks({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  const id = useId();
  const [url, setUrl] = useState('');
  const [title, setTitle] = useState('');
  const [kind, setKind] = useState<LinkKind>('brief');
  const [problem, setProblem] = useState<string>();
  const write = useMutation({
    mutationFn: (links: CampaignLink[]) => patchCampaign(campaign.key, { links }, campaign.version),
    onError: (error) => {
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      setProblem(actionErrorText(error));
    },
  });
  const add = (): void => {
    setProblem(undefined);
    if (!isHttpUrl(url.trim())) {
      setProblem('Enter the link as an http or https URL.');
      return;
    }
    write.mutate(
      [
        ...campaign.links,
        { url: url.trim(), title: title.trim() === '' ? url.trim() : title.trim(), kind },
      ],
      {
        onSuccess: () => {
          setUrl('');
          setTitle('');
        },
      },
    );
  };
  return (
    <section aria-label="Links and assets" className="flex flex-col gap-2.5">
      <h3 className="text-[13px] font-semibold">Links and assets</h3>
      <div className="rounded-lg border border-line bg-surface px-3.5 py-1.5">
        {campaign.links.length === 0 ? (
          <p className="py-6 text-center text-sm text-fg-3">No links or assets yet.</p>
        ) : (
          <ul>
            {campaign.links.map((l, i) => (
              <li
                key={`${l.url}-${String(i)}`}
                className="flex min-w-0 items-center gap-2.5 border-t border-line py-2 first:border-t-0"
              >
                <span className={TAG_KIND}>{LINK_KIND_LABEL[l.kind]}</span>
                <span className="min-w-0 flex-1">
                  <a
                    href={l.url}
                    target="_blank"
                    rel="noreferrer noopener"
                    className="font-medium hover:underline"
                  >
                    {l.title}
                  </a>
                  <span className="block truncate font-mono text-[11.5px] text-fg-3">{l.url}</span>
                </span>
                {editable ? (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={write.isPending}
                    aria-label={`Remove ${l.title}`}
                    onClick={() => {
                      setProblem(undefined);
                      write.mutate(campaign.links.filter((_, index) => index !== i));
                    }}
                  >
                    Remove
                  </Button>
                ) : null}
              </li>
            ))}
          </ul>
        )}
      </div>
      {editable ? (
        <form
          aria-label="Add a link or asset"
          noValidate
          className="grid grid-cols-1 items-end gap-2 min-[900px]:grid-cols-[2fr_1.5fr_1fr_auto]"
          onSubmit={(event) => {
            event.preventDefault();
            add();
          }}
        >
          <div className="flex flex-col gap-[5px]">
            <label htmlFor={`${id}-url`} className={LABEL}>
              Link URL
            </label>
            <Input
              id={`${id}-url`}
              type="url"
              value={url}
              placeholder="https://docs.acme.example/brief"
              onChange={(event) => {
                setUrl(event.target.value);
              }}
            />
          </div>
          <div className="flex flex-col gap-[5px]">
            <label htmlFor={`${id}-title`} className={LABEL}>
              Link title
            </label>
            <Input
              id={`${id}-title`}
              value={title}
              placeholder="Campaign brief"
              onChange={(event) => {
                setTitle(event.target.value);
              }}
            />
          </div>
          <div className="flex flex-col gap-[5px]">
            <label htmlFor={`${id}-kind`} className={LABEL}>
              Kind
            </label>
            <select
              id={`${id}-kind`}
              className={SELECT_CLASS}
              value={kind}
              onChange={(event) => {
                setKind(event.target.value as LinkKind);
              }}
            >
              {LINK_KINDS.map((k) => (
                <option key={k} value={k}>
                  {LINK_KIND_LABEL[k]}
                </option>
              ))}
            </select>
          </div>
          <Button type="submit" disabled={write.isPending}>
            <Icon icon={Plus} size={14} />
            Add link
          </Button>
        </form>
      ) : null}
      {problem ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {problem}
        </p>
      ) : null}
    </section>
  );
}
