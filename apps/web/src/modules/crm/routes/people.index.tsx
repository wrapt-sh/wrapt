import { createFileRoute } from '@tanstack/react-router';
import { ContactsList } from '../components/ContactsList';
import { CrmLayout } from '../components/CrmLayout';
import { crmSearchSchema } from '../search-params';

export const Route = createFileRoute('/crm/people/')({
  validateSearch: crmSearchSchema,
  component: ContactsRoute,
});

/** `/crm/people`: the Contacts tab. */
function ContactsRoute() {
  const search = Route.useSearch();
  return (
    <CrmLayout search={search} contactsTab>
      <ContactsList search={search} />
    </CrmLayout>
  );
}
