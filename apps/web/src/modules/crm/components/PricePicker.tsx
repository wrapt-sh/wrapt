export interface PickerOption {
  /** The Stripe price id (the select's value, never shown). */
  id: string;
  /** The nickname, with "(archived in Stripe)" when the deal keeps an archived price. */
  label: string;
}

export interface PickerGroup {
  /** The Stripe product id. */
  product: string;
  /** The product name. */
  name: string;
  options: readonly PickerOption[];
}

/** The mockup's `.select` in the Deal value section: a native select with prices grouped by product. */
export function PricePicker({
  value,
  groups,
  noneLabel,
  disabled,
  onChange,
}: {
  /** The deal's price id; an empty string is "No price". */
  value: string;
  groups: readonly PickerGroup[];
  noneLabel: string;
  disabled: boolean;
  onChange: (priceId: string) => void;
}) {
  return (
    <select
      aria-label="Stripe price"
      value={value}
      disabled={disabled}
      className="h-control-sm max-w-[260px] rounded-sm border border-line-control bg-surface px-2 text-md text-fg focus:border-accent focus:[box-shadow:var(--ring-focus)] focus:outline-none disabled:opacity-50"
      onChange={(event) => {
        onChange(event.target.value);
      }}
    >
      <option value="">{noneLabel}</option>
      {groups.map((group) => (
        <optgroup key={group.product} label={group.name}>
          {group.options.map((option) => (
            <option key={option.id} value={option.id}>
              {option.label}
            </option>
          ))}
        </optgroup>
      ))}
    </select>
  );
}
