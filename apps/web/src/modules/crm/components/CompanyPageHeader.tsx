import { Button, Icon, MenuItem } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { ChevronDown, ChevronRight, ChevronUp, Copy } from 'lucide-react';
import { notify } from '@/shell/sdk';
import { useCompanyContext, useCompanyContextId } from '../hooks/useCompanyContext';
import { companyUrl, writeClipboard } from '../model/copy';
import { companyCompose } from '../model/compose';
import type { Company } from '../types';
import { CompanyActions } from './MergeActions';
import { SendEmailButton } from './SendEmailButton';

/** The id of the Timeline's wrapper on the company page, where "View on timeline" scrolls to. */
export const TIMELINE_ID = 'company-timeline';

/**
 * The company page's top bar (mockup `companyPageView`): the breadcrumb Companies, key and name,
 * the "..." menu (Copy link, Copy key, and Merge into… for admins) and, when the pipeline or the
 * Companies list opened this page, its position with next and previous (`J` and `K`).
 * `refId` is the route's key, a deal key on `/crm/deals/D-n`; the list holds either spelling.
 */
export function CompanyPageHeader({
  company,
  refId,
}: {
  company: Pick<Company, 'key' | 'name'> & Partial<Pick<Company, 'contacts'>>;
  refId: string;
}) {
  const ctx = useCompanyContext([refId, company.key], useCompanyContextId());
  const copy = (what: string, text: string) => {
    void writeClipboard(text).then((result) => {
      notify({ title: result === 'Copied' ? `Copied ${what}` : result });
    });
  };
  const hasPosition = ctx.position !== null && ctx.total !== null;
  return (
    <header className="flex min-h-10 items-center gap-2 border-b border-line px-4 py-1.5 text-md md:px-6">
      <nav aria-label="Breadcrumb" className="flex min-w-0 flex-1 items-center gap-1.5">
        <Link to="/crm/companies" className="shrink-0 text-fg-2 hover:text-fg">
          Companies
        </Link>
        <Icon icon={ChevronRight} size={14} className="shrink-0 text-fg-3" />
        <span className="shrink-0 font-mono text-sm text-fg-2">{company.key}</span>
        <span aria-current="page" className="min-w-0 truncate">
          {company.name}
        </span>
        <CompanyActions
          company={{ key: company.key, name: company.name }}
          surface="page"
          extra={
            <>
              <MenuItem
                icon={Copy}
                onClick={() => {
                  copy('link', companyUrl(company.key, window.location.origin));
                }}
              >
                Copy link
              </MenuItem>
              <MenuItem
                icon={Copy}
                onClick={() => {
                  copy('key', company.key);
                }}
              >
                Copy key
              </MenuItem>
            </>
          }
        />
      </nav>
      <SendEmailButton
        prefill={companyCompose({
          key: company.key,
          name: company.name,
          contacts: company.contacts ?? [],
        })}
        onViewTimeline={() => {
          document.getElementById(TIMELINE_ID)?.scrollIntoView({ behavior: 'smooth' });
        }}
      />
      {hasPosition && (
        <div className="flex shrink-0 items-center gap-1 text-sm text-fg-2">
          <span
            aria-live="polite"
            aria-label={`Company ${String(ctx.position)} of ${String(ctx.total)}`}
          >
            {ctx.position} / {ctx.total}
          </span>
          <Button
            size="sm"
            variant="ghost"
            aria-label="Next company"
            title="Next company (J)"
            aria-keyshortcuts="J"
            disabled={ctx.nextKey === null}
            onClick={ctx.goNext}
          >
            <Icon icon={ChevronDown} size={14} />
          </Button>
          <Button
            size="sm"
            variant="ghost"
            aria-label="Previous company"
            title="Previous company (K)"
            aria-keyshortcuts="K"
            disabled={ctx.prevKey === null}
            onClick={ctx.goPrev}
          >
            <Icon icon={ChevronUp} size={14} />
          </Button>
        </div>
      )}
    </header>
  );
}
