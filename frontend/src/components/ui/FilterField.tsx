"use client";

import { MagnifyingGlassIcon, XIcon } from "@phosphor-icons/react/ssr";

/** A small "filter this list" box: narrows what is already on the page as you type, with a clear button. */
export default function FilterField({ value, onChange, label, placeholder, className = "" }: { value: string; onChange: (v: string) => void; label: string; placeholder?: string; className?: string }) {
  return (
    <div className={`field flex items-center gap-1.5 h-8 px-2.5 ${className}`}>
      <MagnifyingGlassIcon size={14} color="var(--ink-dim)" aria-hidden className="shrink-0" />
      <input
        type="search"
        aria-label={label}
        placeholder={placeholder ?? label}
        className="flex-1 min-w-0 bg-transparent outline-none text-[13px]"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape" && value) {
            e.stopPropagation();
            onChange("");
          }
        }}
      />
      {value && (
        <button type="button" aria-label={`Clear: ${label}`} className="btn btn-ghost btn-sm -mr-1.5 w-6 px-0 shrink-0" onClick={() => onChange("")}>
          <XIcon size={14} aria-hidden />
        </button>
      )}
    </div>
  );
}

/** Whether `text` holds every word of `filter`, in any order and any case. An empty filter matches all. */
export function matchesFilter(text: string, filter: string): boolean {
  const hay = text.toLowerCase();
  return filter.toLowerCase().split(/\s+/).filter(Boolean).every((w) => hay.includes(w));
}
