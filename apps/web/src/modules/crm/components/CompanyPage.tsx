import { useRouter } from '@tanstack/react-router';
import { useEffect } from 'react';
import { SentPanel, useShortcutScope } from '@/shell/sdk';
import { COMPANY_PAGE_SCOPE, useAdoptCompanyPeekContext } from '../hooks/useCompanyContext';
import { useCrmLive } from '../hooks/useCrmLive';
import { isDealRef, useCompanyDrawer } from '../hooks/useCompanyDrawer';
import { CompanyHead, CompanySections } from './CompanyDrawer';
import { CompanyPageHeader, TIMELINE_ID } from './CompanyPageHeader';
import { CompanyPropertiesSidebar } from './CompanyPropertiesSidebar';
import { CompanyTimeline } from './CompanyTimeline';
import { DealList } from './DealState';
import { RedirectNotice, useMergedFrom } from './RedirectNotice';

/**
 * The full company page (S4, mockup `companyPageView`): a header bar, then two columns. The main
 * column is the drawer's sections with the Timeline after them; the aside is the Properties.
 * `/crm/companies/C-n` is the company; `/crm/deals/D-n` is the same page with that deal selected,
 * so a closed deal shows its outcome and Reopen and the address keeps the selection.
 */
export function CompanyPage({ refId }: { refId: string }) {
  useCrmLive();
  const router = useRouter();
  useShortcutScope(COMPANY_PAGE_SCOPE);
  useAdoptCompanyPeekContext(refId);
  const data = useCompanyDrawer(refId);
  const redirect = data.redirect;
  const byDeal = isDealRef(refId);
  // A merged key (company or deal) opens its survivor: replace the route, keep the old key for the notice.
  useEffect(() => {
    if (redirect === undefined) return;
    void router.navigate({
      to: byDeal ? '/crm/deals/$key' : '/crm/companies/$key',
      params: { key: redirect.to },
      state: { mergedFrom: redirect.from },
      replace: true,
    } as never);
  }, [router, redirect, byDeal]);
  const mergedFrom = useMergedFrom(redirect?.from);
  if (data.isError)
    return (
      <p role="alert" className="px-6 py-5 text-md text-bad-ink">
        This company could not be loaded.
      </p>
    );
  if (data.company === undefined)
    return (
      <p role="status" className="px-6 py-5 text-md text-fg-3">
        Loading…
      </p>
    );
  const { company, summary, deal, pipeline, toReview } = data;
  return (
    <div data-deal={byDeal ? refId : undefined}>
      <div className="sticky top-0 z-10 bg-bg">
        <CompanyPageHeader company={company} refId={refId} />
      </div>
      {/* The mockup's `.tp-body`: two columns, one below 900px with the Properties first. */}
      <div className="mx-auto grid w-full max-w-[1120px] grid-cols-[minmax(0,1fr)_260px] items-start gap-x-14 gap-y-7 px-8 pt-9 pb-20 max-[900px]:grid-cols-[minmax(0,1fr)] max-[900px]:px-4 max-[900px]:pt-6 max-[900px]:pb-[60px]">
        <div className="flex min-w-0 flex-col gap-7">
          <div>
            <CompanyHead
              large
              company={company}
              summary={summary}
              deal={deal}
              pipeline={pipeline}
            />
            <RedirectNotice from={mergedFrom} what={byDeal ? 'deal' : 'company'} />
          </div>
          {summary ? <DealList deals={company.deals} selected={summary.key} page /> : null}
          <SentPanel sourceKind="crm_company" sourceRef={company.key} />
          <CompanySections
            company={company}
            summary={summary}
            deal={deal}
            pipeline={pipeline}
            toReview={toReview}
          />
          <div id={TIMELINE_ID}>
            <CompanyTimeline company={company.key} />
          </div>
        </div>
        <aside
          aria-label="Company properties"
          className="sticky top-[76px] max-[900px]:static max-[900px]:order-first"
        >
          <CompanyPropertiesSidebar
            company={company}
            summary={summary}
            deal={deal}
            pipeline={pipeline}
            shortcuts={{ scope: COMPANY_PAGE_SCOPE, idPrefix: 'crm.company-page' }}
          />
        </aside>
      </div>
    </div>
  );
}
