"use client";

import ErrorLine, { failure, type Failure } from "@/components/ErrorLine";
import { useState } from "react";
import { useUpdateSettings } from "@/lib/queries/settings";
import type { AppSettings } from "@/lib/types";
import { PanelHead } from "./shared";

/* One person's recall preference: it changes only their own ranking, never what recall returns. */
export function RecallSection({ settings }: { settings: AppSettings }) {
  const updateSettings = useUpdateSettings();
  const [error, setError] = useState<Failure | null>(null);

  async function save(on: boolean) {
    setError(null);
    try {
      await updateSettings.mutateAsync({ personalise_ranking: on });
    } catch (e) {
      setError(failure(e, "Could not save the setting. Try again."));
    }
  }

  return (
    <section className="flex flex-col gap-5">
      <PanelHead title="Recall">How search results are ordered for you.</PanelHead>
      <div className="ledger p-5 flex items-start justify-between gap-4">
        <div className="flex flex-col gap-1">
          <label htmlFor="personalise-ranking" className="text-[14px] font-medium">
            Rank what I use higher
          </label>
          <p id="personalise-ranking-help" className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
            People and topics you open, write about and link rank a little higher in your recall results. It only changes the order, never
            what is found, and never affects anyone else. Turn it off and nothing about your use is recorded.
          </p>
        </div>
        <input
          id="personalise-ranking"
          type="checkbox"
          role="switch"
          aria-describedby="personalise-ranking-help"
          checked={settings.personalise_ranking !== false}
          disabled={updateSettings.isPending}
          onChange={(e) => save(e.target.checked)}
          className="mt-1 h-5 w-5 shrink-0 accent-[var(--accent)]"
        />
      </div>
      {error && <ErrorLine error={error} />}
    </section>
  );
}
