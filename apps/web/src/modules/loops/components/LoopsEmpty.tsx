import { buttonVariants, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { Plus } from 'lucide-react';
import { unavailableText } from '../format';
import { templatesQuery } from '../requests';

/** No loops yet: a card per template, the unavailable ones disabled with their reason (D6). */
export function LoopsEmpty() {
  const templates = useQuery(templatesQuery());
  return (
    <div className="flex max-w-[980px] flex-col gap-4 px-7 pt-6 pb-10 max-[860px]:px-4">
      <div className="flex flex-col gap-1">
        <h2 className="text-xl font-semibold tracking-[-0.015em]">No loops yet</h2>
        <p className="text-md text-fg-2">
          A loop is recurring work an agent does on a schedule or when someone starts it. Start from
          a template or write your own.
        </p>
      </div>
      <ul className="grid grid-cols-[repeat(auto-fill,minmax(260px,1fr))] gap-3">
        {templates.data?.items.map((template) => (
          <li key={template.id}>
            {template.available ? (
              <Link
                to="/loops"
                search={{ new: 1, template: template.id }}
                className="flex h-full flex-col gap-1 rounded-lg border border-line bg-surface px-3.5 py-3 hover:bg-hover"
              >
                <span className="font-medium">{template.name}</span>
                <span className="text-sm text-fg-2">{template.description}</span>
              </Link>
            ) : (
              <button
                type="button"
                disabled
                title={unavailableText(template)}
                className="flex h-full w-full flex-col gap-1 rounded-lg border border-line bg-sunken px-3.5 py-3 text-left opacity-70"
              >
                <span className="font-medium">{template.name}</span>
                <span className="text-sm text-fg-2">{template.description}</span>
                <span className="text-sm text-fg-3">{unavailableText(template)}</span>
              </button>
            )}
          </li>
        ))}
      </ul>
      <div>
        <Link to="/loops" search={{ new: 1 }} className={buttonVariants({ variant: 'primary' })}>
          <Icon icon={Plus} size={14} />
          Custom loop
        </Link>
      </div>
    </div>
  );
}
