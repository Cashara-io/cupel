"use client";

import { useState } from "react";
import CopyButton from "@/components/bits/CopyButton";
import ErrorLine, { failure, type Failure } from "@/components/ErrorLine";
import { useServerSignup, useSetServerSignup } from "@/lib/queries/admin";
import { PanelHead, StatusLine } from "./shared";

import { PRODUCT_NAME } from "@/lib/brand";

type Mode = "open" | "invite" | "closed";

/** The three choices, each with a plain line saying what it means for the people who are not here yet. */
const CHOICES: { value: Mode; label: string; meaning: string }[] = [
  { value: "open", label: "Anyone", meaning: "Anyone who can reach this server can create an account." },
  {
    value: "invite",
    label: "Only people on a list",
    meaning: "Only the email addresses you list can create an account on their own. Anyone you invite with a link can too.",
  },
  { value: "closed", label: "No one", meaning: "Nobody can create an account on their own. You bring people in with an invitation link." },
];

const STATUS: Record<Mode, string> = { open: "Anyone can sign up", invite: "Only people on the list", closed: "Closed" };

/** One address per line, or separated by commas or spaces. */
function parseList(text: string): string[] {
  return text
    .split(/[\s,;]+/)
    .map((e) => e.trim())
    .filter(Boolean);
}

/**
 * Who may create an account, and whether the sign-in page shows the password form. Only the server's operator
 * sees it (the server checks). Pinned by `SIGNUP_LOCKED` it shows what the server's settings say and changes nothing.
 */
export function SignupPanel() {
  const query = useServerSignup();
  const s = query.data;
  if (query.isError) return <ErrorLine error={failure(query.error, "Could not load the sign-up settings. Reload to try again.")} />;
  if (!s) return null;
  return <Form s={s} />;
}

function Form({ s }: { s: NonNullable<ReturnType<typeof useServerSignup>["data"]> }) {
  const set = useSetServerSignup();
  const [mode, setMode] = useState<Mode>(s.mode as Mode);
  const [list, setList] = useState(s.allowlist.join("\n"));
  const [hide, setHide] = useState(s.hide_password_form);
  const [error, setError] = useState<Failure | null>(null);
  const [saved, setSaved] = useState(false);
  const locked = s.locked;
  const emails = parseList(list);
  const dirty = mode !== s.mode || hide !== s.hide_password_form || (mode === "invite" && emails.join(",") !== s.allowlist.join(","));

  async function save(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    setSaved(false);
    try {
      const r = await set.mutateAsync({
        mode,
        // the list is sent with the mode, so choosing "Only people on a list" and typing it is one save
        ...(mode === "invite" ? { allowlist: emails } : {}),
        hide_password_form: hide,
      });
      // the server lowercases and de-duplicates the list: show what it kept
      if (mode === "invite") setList(r.allowlist.join("\n"));
      setSaved(true);
    } catch (err) {
      setError(failure(err, "Could not save the sign-up settings. Try again."));
    }
  }

  const hideBlocked = !s.sso_available && !s.hide_password_form;

  return (
    <form onSubmit={save} className="flex flex-col gap-5" data-testid="signup-panel" aria-label="Sign-up settings">
      <PanelHead
        title="Who can create an account"
        status={
          <StatusLine tone={s.mode === "open" ? "warning" : "good"}>
            {STATUS[s.mode as Mode]}
            {locked ? " · set by the server" : ""}
          </StatusLine>
        }
      >
        This applies to the whole server, in every organisation. The first account on a new server can always be created, and an invitation link always
        works.
      </PanelHead>

      {locked && (
        <p className="text-body flex flex-wrap items-center gap-x-2" style={{ color: "var(--ink-dim)" }} data-testid="signup-locked">
          This is set in your server&apos;s settings (SIGNUP, pinned by SIGNUP_LOCKED), so it can&apos;t be changed here. To change it, edit{" "}
          <code className="font-mono text-[13px]">SIGNUP</code> where {PRODUCT_NAME} is installed and restart it.
          <CopyButton value="SIGNUP" label="Copy setting name" size="sm" className="btn-ghost" />
        </p>
      )}

      <fieldset className="flex flex-col gap-3" disabled={locked || set.isPending}>
        <legend className="label mb-1">Who can create an account on their own</legend>
        {CHOICES.map((c) => (
          <label key={c.value} className="flex items-start gap-3 cursor-pointer" htmlFor={`signup-${c.value}`}>
            <input
              id={`signup-${c.value}`}
              type="radio"
              name="signup-mode"
              value={c.value}
              checked={mode === c.value}
              onChange={() => setMode(c.value)}
              aria-describedby={`signup-${c.value}-meaning`}
              className="mt-1 h-4 w-4 shrink-0 accent-[var(--accent)]"
            />
            <span className="flex flex-col">
              <span className="text-reading font-medium">{c.label}</span>
              <span id={`signup-${c.value}-meaning`} className="text-body" style={{ color: "var(--ink-dim)" }}>
                {c.meaning}
              </span>
            </span>
          </label>
        ))}

        {mode === "invite" && (
          <div className="flex flex-col gap-1.5 pl-7">
            <label htmlFor="signup-allowlist" className="label">
              Email addresses that can sign up
            </label>
            <textarea
              id="signup-allowlist"
              rows={5}
              spellCheck={false}
              className="field px-3 py-2 text-reading font-mono"
              placeholder={"ana@example.com\nsam@example.com"}
              value={list}
              onChange={(e) => setList(e.target.value)}
              aria-describedby="signup-allowlist-hint"
            />
            <p id="signup-allowlist-hint" className="text-detail" style={{ color: "var(--ink-dim)" }}>
              One per line. {emails.length === 0 ? "With no one on the list, only invitation links work." : `${emails.length} address${emails.length === 1 ? "" : "es"}.`}
            </p>
          </div>
        )}
      </fieldset>

      <fieldset className="flex flex-col gap-2" disabled={locked || set.isPending}>
        <legend className="label mb-1">Sign-in page</legend>
        <label className="flex items-start gap-3 cursor-pointer" htmlFor="hide-password-form">
          <input
            id="hide-password-form"
            type="checkbox"
            role="switch"
            checked={hide}
            disabled={hideBlocked}
            onChange={(e) => setHide(e.target.checked)}
            aria-describedby="hide-password-form-meaning"
            className="mt-1 h-5 w-5 shrink-0 accent-[var(--accent)]"
          />
          <span className="flex flex-col">
            <span className="text-reading font-medium">Hide the email and password form</span>
            <span id="hide-password-form-meaning" className="text-body" style={{ color: "var(--ink-dim)" }}>
              {hideBlocked
                ? "Set up single sign-on first. Without it, hiding the form would leave nobody able to sign in."
                : "People sign in with the single sign-on button only. Your own account must have signed in with it at least once. Passwords still work if someone opens the sign-in page with ?password=1, and your server's SHOW_PASSWORD_FORM=1 setting shows the form again for everyone."}
            </span>
          </span>
        </label>
        {s.password_form_forced && s.hide_password_form && (
          <p className="text-detail pl-8" style={{ color: "var(--ink-dim)" }}>
            SHOW_PASSWORD_FORM is on for this server, so the form is showing whatever you choose here.
          </p>
        )}
      </fieldset>

      {error && <ErrorLine error={error} />}
      {saved && !dirty && !error && (
        <p role="status" className="text-body" style={{ color: "var(--ink-dim)" }}>
          Saved.
        </p>
      )}
      <button type="submit" disabled={!dirty || locked || set.isPending} aria-busy={set.isPending} className="btn btn-primary self-start">
        {set.isPending ? "Saving…" : "Save"}
      </button>
    </form>
  );
}
