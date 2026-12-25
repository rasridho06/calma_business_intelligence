import { useState } from "react";

export function parseCommaList(raw: string): string[] {
  return raw
    .split(",")
    .map((item) => item.trim())
    .filter((item) => item.length > 0);
}

/**
 * Text input bound to a list. It keeps the raw text while that text still means
 * `value`, so a separator being typed survives; any other change to `value`
 * (undo, discard) replaces the text. Pass a `key` per edited entity.
 */
export function CommaListInput({
  value,
  onChange,
  placeholder,
  className,
}: {
  value: string[];
  onChange: (next: string[]) => void;
  placeholder?: string;
  className?: string;
}): React.JSX.Element {
  const joined = value.join(", ");
  const [text, setText] = useState(joined);
  const shown = parseCommaList(text).join(", ") === joined ? text : joined;

  return (
    <input
      type="text"
      placeholder={placeholder}
      value={shown}
      onChange={(e) => {
        const next = parseCommaList(e.target.value);
        setText(e.target.value);
        if (next.join(", ") !== joined) {
          onChange(next);
        }
      }}
      className={className}
    />
  );
}
