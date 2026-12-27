import { Avatar, Button, Icon } from '@wrapt/ui';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { EntityLink } from '@/shell/sdk';
import type { Contact } from '../types';
import { Dsec } from './Dsec';
import { NewPersonDialog } from './NewPersonDialog';

/** The address to show: the primary one, else the first; masked as the API returned it. */
function shownEmail(contact: Contact): string | undefined {
  return (contact.emails.find((e) => e.primary) ?? contact.emails[0])?.email;
}

/**
 * The contacts of a company (mockup `Contacts`): an avatar, the person's name as a chip link to
 * their page, the title, and the email in mono. Without `dc:crm.pii` the API already masks the
 * address (`j•••@domain`), so it is shown as given.
 */
export function Contacts({
  contacts,
  company,
}: {
  contacts: readonly Contact[];
  /** The company the contacts belong to: "Add contact" opens New person with it preset. */
  company: { key: string; name: string };
}) {
  const [adding, setAdding] = useState(false);
  return (
    <Dsec title="Contacts">
      {contacts.length === 0 ? (
        <span className="text-md text-fg-3">No contacts yet</span>
      ) : (
        contacts.map((contact) => {
          const email = shownEmail(contact);
          return (
            <div
              key={contact.person.key}
              className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]"
            >
              <Avatar name={contact.person.name} />
              <span className="min-w-0 flex-1">
                <EntityLink
                  refId={contact.person.key}
                  className="font-medium text-fg hover:underline"
                >
                  {contact.person.name}
                </EntityLink>
                {contact.title ? <span className="text-fg-3"> {contact.title}</span> : null}
                {contact.is_current ? null : <span className="text-fg-3"> (former)</span>}
              </span>
              {email ? (
                <span className="font-mono text-[11.5px] text-fg-3 select-all">{email}</span>
              ) : null}
            </div>
          );
        })
      )}
      <div>
        <Button
          size="sm"
          onClick={() => {
            setAdding(true);
          }}
        >
          <Icon icon={Plus} size={14} />
          Add contact
        </Button>
      </div>
      {adding ? (
        <NewPersonDialog
          company={company}
          onClose={() => {
            setAdding(false);
          }}
        />
      ) : null}
    </Dsec>
  );
}
