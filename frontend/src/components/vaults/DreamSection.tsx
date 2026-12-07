"use client";

// The tidy-up passes agents ran on one space with `dream`: who, when, how many changes, and Undo. A dream
// only changes what the agent linked or renamed through the usual tools, so undoing one removes those
// links and puts those fields back; anything someone has changed since is left and named.
import ErrorLine, { failure } from "@/components/ErrorLine";
import LoadingSkeleton from "@/components/ui/LoadingSkeleton";
import type { DreamRun, UndoOut } from "@/lib/gen";
import { useUndoDream, useVaultDreams } from "@/lib/queries/vaults";
import type { Vault } from "@/lib/types";
import { DetailSection, ago } from "./bits";

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

/** What an undo did, in a line: how many changes went back and what was left as it is. */
export function undoSummary(r: UndoOut): string {
  const left = r.skipped.length;
  const done = plural(r.undone, "change");
  return left === 0 ? `Undone: ${done} reverted.` : `Undone: ${done} reverted, ${plural(left, "change")} left as ${left === 1 ? "it is" : "they are"} because someone changed ${left === 1 ? "it" : "them"} since.`;
}

export default function DreamSection({ vault }: { vault: Vault }) {
  const query = useVaultDreams(vault.id);
  const undo = useUndoDream(vault.id);
  const runs = query.data;
  return (
    <DetailSection title="Tidy-ups">
      {query.isError && <ErrorLine error={failure(query.error, "Could not load the tidy-ups for this space.")} />}
      {!runs && !query.isError && <LoadingSkeleton label="Loading tidy-ups" rows={2} />}
      {runs && runs.length === 0 && (
        <p role="status" className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
          No tidy-ups yet. When an agent tidies this space, what it linked or renamed is listed here, and you can undo it.
        </p>
      )}
      {undo.isError && <ErrorLine error={failure(undo.error, "Could not undo that tidy-up.")} />}
      {undo.data && (
        <p role="status" className="text-[13px]">
          {undoSummary(undo.data)}
        </p>
      )}
      {runs && runs.length > 0 && (
        <ul className="hairline-rows" aria-label="Tidy-ups">
          {runs.map((r) => (
            <RunRow key={r.id} run={r} busy={undo.isPending && undo.variables === r.id} onUndo={() => undo.mutate(r.id)} />
          ))}
        </ul>
      )}
    </DetailSection>
  );
}

function RunRow({ run, busy, onUndo }: { run: DreamRun; busy: boolean; onUndo: () => void }) {
  const who = run.user_email ?? "Someone who has left";
  return (
    <li className="py-2 flex items-center gap-3 min-h-11">
      <span className="flex-1 min-w-0 flex flex-col">
        <span className="text-[14px] font-medium truncate">{who}</span>
        <span className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
          {ago(run.started_at)} · {run.changes === 0 ? "no changes" : plural(run.changes, "change")}
          {run.undone && " · undone"}
        </span>
      </span>
      {run.can_undo && (
        <button type="button" className="btn btn-sm" onClick={onUndo} disabled={busy} aria-label={`Undo the tidy-up by ${who}`}>
          {busy ? "Undoing…" : "Undo"}
        </button>
      )}
    </li>
  );
}
