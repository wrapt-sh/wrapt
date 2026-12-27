import type { RefComponentProps } from '@/shell/sdk';
import { useCompanyDrawer } from '../hooks/useCompanyDrawer';
import { EYEBROW } from './Dsec';
import { CompanyActions } from './MergeActions';

/**
 * The company peek's header row, after the ref (mockup `drawer-h`): the "Company" eyebrow and the
 * actions menu (Merge into…, admins only). The stage moved to the Properties in the body. The shell
 * supplies the ref, Open full page, Copy link and Close.
 */
export function CompanyPeekHeader({ refId }: RefComponentProps) {
  const data = useCompanyDrawer(refId);
  return (
    <>
      <span className={EYEBROW}>Company</span>
      {data.company ? (
        <CompanyActions
          company={{ key: data.company.key, name: data.company.name }}
          surface="drawer"
        />
      ) : null}
    </>
  );
}
