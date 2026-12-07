import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { deleteSavedAnswer, listSavedAnswers } from "@/lib/gen";
import { call } from "./client";

export const answerKeys = {
  all: ["saved-answers"] as const,
  list: (vault: string) => [...answerKeys.all, vault] as const,
};

/** A saved answer: kept with the memories it cites. Never a fact and never evidence. */
export type SavedAnswer = {
  id: string;
  vault: string;
  question: string;
  answer: string;
  /** Memory ids. */
  cited: string[];
  /** A cited memory was deleted or changed since: recall no longer returns this answer. */
  stale: boolean;
  /** Saved by the caller. */
  mine: boolean;
  created_at: string;
};

/** The answers saved in a space, newest first, stale ones included so they can be deleted. */
export const useSavedAnswers = (vault: string, enabled = true) =>
  useQuery({
    queryKey: answerKeys.list(vault),
    queryFn: async () => (await call(listSavedAnswers({ query: { vault_id: vault } }))).results as SavedAnswer[],
    enabled,
  });

/** Any member who can write to the space can delete one. */
export const useDeleteSavedAnswer = (vault: string) => {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => call(deleteSavedAnswer({ path: { answer_id: id } })),
    onSuccess: () => qc.invalidateQueries({ queryKey: answerKeys.list(vault) }),
  });
};
