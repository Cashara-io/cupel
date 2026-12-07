"use client";

// The answers kept in a space (#274), in the space's panel: the question, the answer, how many memories it
// rests on, and a delete. A saved answer is never a fact and never evidence, and it says so. One goes out of
// date when a memory it cites is deleted or changes: recall then stops returning it, and it stays here so it
// can be deleted. Agents save them (`answer_save`, naming the memories); there is no button for it here.
import { useState } from "react";
import { TrashIcon } from "@phosphor-icons/react/ssr";
import ConfirmDialog from "@/components/ui/ConfirmDialog";
import ErrorLine, { failure } from "@/components/ErrorLine";
import StatusLabel from "@/components/ui/StatusLabel";
import Tooltip from "@/components/bits/Tooltip";
import LoadingSkeleton from "@/components/ui/LoadingSkeleton";
import { useDeleteSavedAnswer, useSavedAnswers, type SavedAnswer } from "@/lib/queries/answers";
import { DetailSection, ICON, ago } from "./bits";

function Row({ a, onDelete }: { a: SavedAnswer; onDelete: (a: SavedAnswer) => void }) {
  const cites = `${a.cited.length} ${a.cited.length === 1 ? "memory" : "memories"}`;
  return (
    <li className="flex items-start justify-between gap-3 py-3" data-testid="saved-answer">
      <div className="flex min-w-0 flex-col gap-1" style={a.stale ? { color: "var(--ink-dim)" } : undefined}>
        <p className="text-reading font-medium truncate" title={a.question}>
          {a.question}
        </p>
        <p className="text-detail line-clamp-3 [overflow-wrap:anywhere]" title={a.answer}>
          {a.answer}
        </p>
        <p className="text-caption flex flex-wrap items-center gap-x-2" style={{ color: "var(--ink-dim)" }}>
          {a.stale && (
            <Tooltip label="A memory it cites was deleted or changed, so recall no longer returns it">
              <span>
                <StatusLabel tone="warning">Out of date</StatusLabel>
              </span>
            </Tooltip>
          )}
          <span>Rests on {cites}</span>
          <span>· Saved {ago(a.created_at) ?? "earlier"}{a.mine ? " by you" : ""}</span>
        </p>
      </div>
      <Tooltip label="Delete this saved answer">
        <button type="button" className="btn btn-sm shrink-0" aria-label={`Delete the saved answer “${a.question}”`} onClick={() => onDelete(a)}>
          <TrashIcon {...ICON} aria-hidden />
        </button>
      </Tooltip>
    </li>
  );
}

export default function SavedAnswers({ vaultId, vaultName }: { vaultId: string; vaultName: string }) {
  const query = useSavedAnswers(vaultId);
  const remove = useDeleteSavedAnswer(vaultId);
  const [confirm, setConfirm] = useState<SavedAnswer | null>(null);
  const answers = query.data ?? [];

  return (
    <DetailSection title="Saved answers">
      <p className="text-detail" style={{ color: "var(--ink-dim)" }}>
        Answers an agent kept with the memories they rest on. They are not facts and never count as evidence. Recall returns one when its
        question matches, until a memory it cites changes.
      </p>
      {query.isLoading ? (
        <LoadingSkeleton />
      ) : query.isError ? (
        <ErrorLine error={failure(query.error, "Couldn't load the saved answers.")} />
      ) : answers.length === 0 ? (
        <p className="text-detail" role="status">
          Nothing saved in “{vaultName}” yet. An agent saves one with <code>answer_save</code>.
        </p>
      ) : (
        <ul className="hairline-rows" aria-label={`Saved answers in ${vaultName}`}>
          {answers.map((a) => (
            <Row key={a.id} a={a} onDelete={setConfirm} />
          ))}
        </ul>
      )}
      <ConfirmDialog
        open={confirm !== null}
        title="Delete this saved answer?"
        confirmLabel="Delete"
        danger
        busy={remove.isPending}
        error={remove.error ? failure(remove.error, "Couldn't delete it.").message : undefined}
        onCancel={() => {
          remove.reset();
          setConfirm(null);
        }}
        onConfirm={() => confirm && remove.mutate(confirm.id, { onSuccess: () => setConfirm(null) })}
      >
        <p>
          “{confirm?.question}” goes from “{vaultName}”. The memories it rests on are not touched.
        </p>
      </ConfirmDialog>
    </DetailSection>
  );
}
