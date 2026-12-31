import { MailDeliveryForm } from '@/shell/mail-delivery/MailDeliveryForm';
import { MAIL_COPY } from '@/shell/mail-delivery/copy';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { useShellServices } from '@/shell/services';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { Panel } from '../system/shared';

/**
 * Admin → Email delivery (OS6j, ADR-0120 step 8; mockup `obMailBody`): the instance's outgoing
 * mail for invites, reset links and sign-up confirmations. Admin only. Not the Mail module, which sends from each person's own Gmail.
 */
export function EmailDeliverySection() {
  const { user } = useShellServices();
  const mailOn = usePluginEnabled('mail');
  if (user.role !== 'admin') return null;
  return (
    <SectionFrame
      title={MAIL_COPY.sectionTitle}
      lead={mailOn ? `${MAIL_COPY.sectionLead} ${MAIL_COPY.notMailModule}` : MAIL_COPY.sectionLead}
    >
      <Panel title="Outgoing mail">
        <div className="p-3.5">
          <MailDeliveryForm idPrefix="adm" returnTo="/admin/email" />
        </div>
      </Panel>
    </SectionFrame>
  );
}
