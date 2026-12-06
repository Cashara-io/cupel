import { keepPreviousData, useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { searchThreads, type ThreadHit } from "@/lib/gen";
import type { EntitySummary, ToolHit } from "@/lib/types";
import { call } from "./client";
import { invoke } from "./tools";

/** What the search page narrows by. `space` is a memory space's id, `kind` an entity kind, and the
 * dates are whole days (`YYYY-MM-DD`); an empty string means "no limit". */
export type SearchFilters = { space: string; kind: string; since: string; until: string };

export const searchKeys = {
  all: ["search"] as const,
  topics: (query: string, f: SearchFilters) => [...searchKeys.all, "topics", query, f.space, f.kind] as const,
  memories: (query: string, f: SearchFilters, limit: number) => [...searchKeys.all, "memories", query, f.space, f.since, f.until, limit] as const,
  items: (query: string, f: SearchFilters) => [...searchKeys.all, "items", query, f.space, f.since, f.until] as const,
  chats: (query: string, limit: number) => [...searchKeys.all, "chats", query, limit] as const,
  kinds: () => [...searchKeys.all, "kinds"] as const,
};

/** Results fetched per page of people and topics, and of documents and saved items. */
export const SEARCH_PAGE = 20;
/** Memories asked for at first, and the most `recall` returns in one call. */
export const MEMORIES_FIRST = 30;
export const MEMORIES_MAX = 100;

/** An entity match; `entities_search` says which space each one is in. */
export type TopicHit = EntitySummary & { vault?: string };
type TopicPage = { results: TopicHit[]; total: number; has_more: boolean };

/** A memory match. `entity` and `entityName` are missing when the entity it was about is gone. */
export type MemoryResult = { id: string; text: string; date: string | null; vault: string; vaultName: string; entity?: string; entityName?: string };
type RecallHit = { id: string; kind: string; text: string; occurred_at: string | null; vault: string; vault_name: string; entity?: string; entity_name?: string };
type RecallOut = { results: RecallHit[]; incomplete?: string[] } | { error: string };

type ItemPage = { results: ToolHit[]; has_more: boolean };

// A tool answers HTTP 200 with `{ error }` for a bad call: here that is a failed search, not "no results".
function ok<T extends object>(res: T | { error: string }): T {
  if ("error" in res) throw new Error(res.error);
  return res;
}

const inSpace = (space: string) => (space ? { vault_id: space } : {});
/** Both ends, for the tools that take a closed range: an open end becomes the far past or today. */
const range = (f: SearchFilters): [string, string] | null =>
  f.since || f.until ? [f.since || "1970-01-01", f.until || new Date().toISOString().slice(0, 10)] : null;

/** People and topics whose name, alias or facts match. Entities carry no date, so the dates do not apply. */
export const useTopicSearch = (query: string, f: SearchFilters, enabled: boolean) =>
  useInfiniteQuery({
    queryKey: searchKeys.topics(query, f),
    queryFn: async ({ pageParam }) =>
      ok(await invoke<TopicPage | { error: string }>("entities_search", { query, limit: SEARCH_PAGE, offset: pageParam, ...(f.kind ? { kind: f.kind } : {}), ...inSpace(f.space) })),
    initialPageParam: 0,
    getNextPageParam: (last, pages) => (last.has_more ? pages.length * SEARCH_PAGE : undefined),
    enabled,
    placeholderData: keepPreviousData,
  });

/** Memories ranked by `recall` (by meaning as well as by words). It has no offset, so "more" asks
 * again with a higher `limit`; `incomplete` is set when part of the search could not run. */
export const useMemorySearch = (query: string, f: SearchFilters, limit: number, enabled: boolean) =>
  useQuery({
    queryKey: searchKeys.memories(query, f, limit),
    queryFn: async (): Promise<{ results: MemoryResult[]; incomplete: boolean; full: boolean }> => {
      const r = range(f);
      const res = ok(await invoke<RecallOut>("recall", { query, limit, ...(r ? { time_range: r } : {}), ...inSpace(f.space) }));
      const results = res.results
        .filter((h) => h.kind === "memory")
        .map((h) => ({ id: h.id, text: h.text, date: h.occurred_at, vault: h.vault, vaultName: h.vault_name, entity: h.entity, entityName: h.entity_name }));
      // recall filled its limit (with memories, records and relations), so a higher limit may hold more
      return { results, incomplete: (res.incomplete?.length ?? 0) > 0, full: res.results.length >= limit };
    },
    enabled,
    placeholderData: keepPreviousData,
  });

/** Passages of uploaded documents and records synced from connected sources. */
export const useItemSearch = (query: string, f: SearchFilters, enabled: boolean) =>
  useInfiniteQuery({
    queryKey: searchKeys.items(query, f),
    queryFn: async ({ pageParam }) =>
      ok(
        await invoke<ItemPage | { error: string }>("search", {
          query,
          // keyword ranking does not shift between pages, so paging shows each match once
          mode: "keyword",
          limit: SEARCH_PAGE,
          offset: pageParam,
          ...(f.since ? { since: f.since } : {}),
          // a date-only end is that whole day, so the range is inclusive at both ends
          ...(f.until ? { until: f.until } : {}),
          ...inSpace(f.space),
        })
      ),
    initialPageParam: 0,
    getNextPageParam: (last, pages) => (last.has_more ? pages.length * SEARCH_PAGE : undefined),
    enabled,
    placeholderData: keepPreviousData,
  });

/** Chats asked for at first, and the most the server returns in one call. */
export const CHATS_FIRST = 20;
export const CHATS_MAX = 100;
export type ChatHit = ThreadHit;

/** Your own chats whose title or messages hold the query. They sit in no memory space, so the space
 * and date filters do not apply; "more" asks again with a higher `limit`. */
export const useChatSearch = (query: string, limit: number, enabled: boolean) =>
  useQuery({
    queryKey: searchKeys.chats(query, limit),
    queryFn: () => call(searchThreads({ query: { q: query, limit } })),
    enabled,
    placeholderData: keepPreviousData,
  });

/** Every entity kind in use: the built-in ones, then the custom kinds of the caller's spaces. */
export const useEntityKinds = () =>
  useQuery({
    queryKey: searchKeys.kinds(),
    queryFn: async () => {
      const res = await invoke<{ built_in: string[]; custom: { kind: string }[] } | { error: string }>("entity_types");
      return "error" in res ? [] : [...res.built_in, ...res.custom.map((c) => c.kind)];
    },
    staleTime: 60_000,
  });
