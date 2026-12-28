import { useRef, type KeyboardEvent, type ReactNode } from 'react';
import { Drawing, Glyph, type DrawingName } from './art';

export interface Choice<T extends string> {
  value: T;
  title: string;
  line?: string;
  disabled?: boolean;
}

interface GroupProps<T extends string, C extends Choice<T>> {
  /** What is being chosen, for a screen reader. */
  label: string;
  className: string;
  style?: React.CSSProperties;
  options: readonly C[];
  value: T | null;
  onChange: (value: T) => void;
  /** The class and the content of one option. */
  itemClass: string;
  children: (option: C, chosen: boolean) => ReactNode;
}

/**
 * A radio group of buttons: one tab stop, the arrow keys move to the next enabled option and
 * choose it, as the native control does.
 */
function ChoiceGroup<T extends string, C extends Choice<T>>({
  label,
  className,
  style,
  options,
  value,
  onChange,
  itemClass,
  children,
}: GroupProps<T, C>) {
  const group = useRef<HTMLDivElement>(null);
  const enabled = options.filter((o) => o.disabled !== true);
  const stop = enabled.some((o) => o.value === value) ? value : (enabled[0]?.value ?? null);

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const forward = event.key === 'ArrowRight' || event.key === 'ArrowDown';
    const back = event.key === 'ArrowLeft' || event.key === 'ArrowUp';
    if (!forward && !back) return;
    event.preventDefault();
    const at = enabled.findIndex((o) => o.value === stop);
    const next = enabled[(at + (forward ? 1 : enabled.length - 1)) % enabled.length];
    if (next === undefined) return;
    onChange(next.value);
    group.current?.querySelector<HTMLButtonElement>(`[data-value="${next.value}"]`)?.focus();
  };

  return (
    <div ref={group} role="radiogroup" aria-label={label} className={className} style={style}>
      {options.map((option) => {
        const chosen = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={chosen}
            data-value={option.value}
            disabled={option.disabled === true}
            tabIndex={option.value === stop ? 0 : -1}
            className={itemClass}
            onKeyDown={onKeyDown}
            onClick={() => {
              onChange(option.value);
            }}
          >
            {children(option, chosen)}
          </button>
        );
      })}
    </div>
  );
}

const count = (n: number) => ({ '--n': n }) as React.CSSProperties;

/** The round mark of a chosen option; `aria-checked` says the same to a screen reader. */
const ChosenMark = ({ chosen }: { chosen: boolean }) => (
  <span className="ob3-mark" aria-hidden="true">
    {chosen ? <Glyph name="check" /> : null}
  </span>
);

interface ChoicesProps<T extends string, C extends Choice<T>> {
  label: string;
  options: readonly C[];
  value: T | null;
  onChange: (value: T) => void;
}

export interface PictureChoice<T extends string> extends Choice<T> {
  art: DrawingName;
  /** A word in the corner of the picture: `Simplest`, `Needs this computer`. */
  badge?: string;
}

/** Large choices with a drawing. */
export function Pictures<T extends string>(props: ChoicesProps<T, PictureChoice<T>>) {
  return (
    <ChoiceGroup
      {...props}
      className="ob3-pics"
      style={count(props.options.length)}
      itemClass="ob3-pic"
    >
      {(option, chosen) => (
        <>
          <span className="ob3-thumb">
            <Drawing name={option.art} />
            {option.badge === undefined ? null : <span className="ob3-badge">{option.badge}</span>}
            <ChosenMark chosen={chosen} />
          </span>
          <span className="ob3-w">
            <span className="ob3-pl">{option.title}</span>
            {option.line === undefined ? null : <span className="ob3-pd">{option.line}</span>}
          </span>
        </>
      )}
    </ChoiceGroup>
  );
}

export interface OptionChoice<T extends string> extends Choice<T> {
  icon?: ReactNode;
}

/** Compact choices in a row: an icon, a title and one line. */
export function Options<T extends string>({
  two = false,
  ...props
}: ChoicesProps<T, OptionChoice<T>> & { two?: boolean }) {
  return (
    <ChoiceGroup {...props} className={two ? 'ob3-opts two' : 'ob3-opts'} itemClass="ob3-opt">
      {(option) => (
        <>
          {option.icon}
          <span>
            <span className="ob3-ot">{option.title}</span>
            {option.line === undefined ? null : <span className="ob3-od">{option.line}</span>}
          </span>
        </>
      )}
    </ChoiceGroup>
  );
}

export interface CardChoice<T extends string> extends OptionChoice<T> {
  pill?: ReactNode;
  /** A word below the line: `Recommended`. */
  note?: string;
}

/** Cards that are themselves the choice. */
export function CardChoices<T extends string>(props: ChoicesProps<T, CardChoice<T>>) {
  return (
    <ChoiceGroup
      {...props}
      className="ob3-cards"
      style={count(props.options.length)}
      itemClass="ob3-card sel"
    >
      {(option, chosen) => (
        <>
          <ChosenMark chosen={chosen} />
          {option.icon}
          <span className="ob3-ct">{option.title}</span>
          {option.pill}
          {option.line === undefined ? null : (
            <span className="ob3-cd">
              {option.line}
              {option.note === undefined ? null : <span className="ps-rec"> {option.note}</span>}
            </span>
          )}
        </>
      )}
    </ChoiceGroup>
  );
}
