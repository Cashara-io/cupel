"use client";

import { Suspense, useEffect, useState } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { ArrowSquareOutIcon, MagnifyingGlassIcon, XIcon } from "@phosphor-icons/react/ssr";
import PageHeader from "@/components/ui/PageHeader";
import EmptyState from "@/components/ui/EmptyState";
import LoadingSkeleton from "@/components/ui/LoadingSkeleton";
import ErrorLine, { failure } from "@/components/ErrorLine";
import Select from "@/components/Select";
import Tooltip from "@/components/bits/Tooltip";
import { documentHref, type ToolHit } from "@/lib/types";
import { queryWords } from "@/lib/queries/tools";
import { useVaults } from "@/lib/queries/vaults";
import {
  CHATS_FIRST,
  CHATS_MAX,
  MEMORIES_FIRST,
  MEMORIES_MAX,
  useChatSearch,
  useEntityKinds,
  useItemSearch,
  useMemorySearch,
  useTopicSearch,
  type ChatHit,
  type MemoryResult,
  type SearchFilters,
  type TopicHit,
} from "@/lib/queries/search";

const MIN_LENGTH = 2;
const DEBOUNCE_MS = 300;
/** Results each group shows on the "All" tab before its "See all" link. */
const PREVIEW = 5;

const TABS = [
  { id: "all", label: "All" },
  { id: "topics", label: "People & topics" },
  { id: "memories", label: "Memories" },
  { id: "items", label: "Documents and saved items" },
  { id: "chats", label: "Chats" },
] as const;
type TabId = (typeof TABS)[number]["id"];
const isTab = (v: string | null): v is TabId => TABS.some((t) => t.id === v);

const WHEN = [
  { value: "", label: "Any time" },
  { value: "7", label: "Past week" },
  { value: "30", label: "Past month" },
  { value: "365", label: "Past year" },
  { value: "custom", label: "Between two dates" },
];
const day = (d: Date) => d.toISOString().slice(0, 10);
const isDay = (v: string | null): v is string => !!v && /^\d{4}-\d{2}-\d{2}$/.test(v);
const daysAgo = (n: number) => day(new Date(Date.now() - n * 86_400_000));

const KIND_WORD: Record<string, string> = { person: "Person", organisation: "Organisation", location: "Place", repository: "Repository", file: "File", symbol: "Function" };
// "open_question" -> "Open question"
const kindWord = (kind: string) => {
  if (KIND_WORD[kind]) return KIND_WORD[kind];
  const words = kind.replace(/[_-]+/g, " ").trim().toLowerCase();
  return words.charAt(0).toUpperCase() + words.slice(1);
};
const CODE_TABLES = new Set(["repository", "file", "symbol"]);

/** The inspector of an entity, in its own space; `memory` points it at the memory that matched. */
function entityHref(id: string, kind: string, vault?: string, memory?: string) {
  const q = new URLSearchParams({ id });
  if (vault) q.set("vault", vault);
  if (memory) q.set("memory", memory);
  return `${CODE_TABLES.has(kind) ? "/code" : "/entities"}?${q}`;
}

function shortDate(iso: string | null): string | null {
  if (!iso) return null;
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? null : d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
}

/** `text` with every occurrence of the query's words in bold. */
function Highlight({ text, words }: { text: string; words: string[] }) {
  if (words.length === 0) return <>{text}</>;
  const escaped = words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  const parts = text.split(new RegExp(`(${escaped.join("|")})`, "gi"));
  return (
    <>
      {parts.map((part, i) =>
        i % 2 === 1 ? (
          <strong key={i} className="font-semibold" style={{ color: "var(--ink)" }}>
            {part}
          </strong>
        ) : (
          part
        )
      )}
    </>
  );
}

// useSearchParams needs a Suspense boundary for the static build.
export default function SearchPage() {
  return (
    <Suspense>
      <Search />
    </Suspense>
  );
}

function Search() {
  const router = useRouter();
  const params = useSearchParams();

  // The address holds the whole search, so a result page can be reloaded, shared or gone back to.
  const q = params.get("q") ?? "";
  const tabParam = params.get("in");
  const tab: TabId = isTab(tabParam) ? tabParam : "all";
  const space = params.get("space") ?? "";
  const kind = params.get("kind") ?? "";
  const when = params.get("when") ?? "";
  const from = params.get("from");
  const to = params.get("to");

  function set(changes: Record<string, string>) {
    const next = new URLSearchParams(params.toString());
    for (const [k, v] of Object.entries(changes)) {
      if (v) next.set(k, v);
      else next.delete(k);
    }
    const qs = next.toString();
    router.replace(qs ? `/search?${qs}` : "/search", { scroll: false });
  }

  // What is typed, ahead of the address by one debounce. When the address's query changes some other
  // way (a new search from the palette, the back button), the field follows it.
  const [typed, setTyped] = useState(q);
  const [seenQ, setSeenQ] = useState(q);
  if (q !== seenQ) {
    setSeenQ(q);
    if (q !== typed.trim()) setTyped(q);
  }
  useEffect(() => {
    const next = typed.trim();
    if (next === q) return;
    const timer = setTimeout(() => set({ q: next }), DEBOUNCE_MS);
    return () => clearTimeout(timer);
    // `set` reads the current address; only what is typed should restart the timer
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [typed, q]);

  const since = when === "custom" ? (isDay(from) ? from : "") : when ? daysAgo(Number(when)) : "";
  const until = when === "custom" && isDay(to) ? to : "";
  const dated = since !== "" || until !== "";
  const filters: SearchFilters = { space, kind, since, until };
  const searching = q.length >= MIN_LENGTH;
  // People and topics carry no date, so a date range leaves them out of "All".
  const showTopics = tab === "topics" || (tab === "all" && !dated);
  const showMemories = tab === "all" || tab === "memories";
  const showItems = tab === "all" || tab === "items";
  // Chats sit in no memory space, so "All" leaves them out while a space is picked. A date does not apply
  // to them either: they keep showing, newest first.
  const showChats = tab === "chats" || (tab === "all" && space === "");

  const [memoryLimit, setMemoryLimit] = useState(MEMORIES_FIRST);
  const topics = useTopicSearch(q, filters, searching && showTopics);
  const memories = useMemorySearch(q, filters, memoryLimit, searching && showMemories);
  const items = useItemSearch(q, filters, searching && showItems);
  const [chatLimit, setChatLimit] = useState(CHATS_FIRST);
  const chats = useChatSearch(q, chatLimit, searching && showChats);

  const vaults = useVaults().data ?? [];
  const spaceName = (id?: string) => {
    const v = id ? vaults.find((x) => x.id === id) : undefined;
    return v ? (v.is_default ? "Personal" : v.name) : null;
  };
  const kinds = useEntityKinds().data ?? [];
  const words = queryWords(q);

  const topicRows = topics.data?.pages.flatMap((p) => p.results) ?? [];
  const topicTotal = topics.data?.pages[0]?.total ?? topicRows.length;
  const memoryRows = memories.data?.results ?? [];
  const seen = new Set<string>();
  const itemRows = (items.data?.pages.flatMap((p) => p.results) ?? []).filter((h) => !seen.has(h.id) && seen.add(h.id));

  const chatRows = chats.data?.results ?? [];
  const chatTotal = chats.data?.total ?? chatRows.length;

  const preview = tab === "all";
  const shown = [showTopics && topics, showMemories && memories, showItems && items, showChats && chats].filter((x) => x !== false);
  const loading = shown.some((x) => x.isPending);
  const failed = shown.find((x) => x.isError);
  const nothing = !loading && !failed && (!showTopics || topicRows.length === 0) && (!showMemories || memoryRows.length === 0) && (!showItems || itemRows.length === 0) && (!showChats || chatRows.length === 0);
  // only the filters this tab shows can be hiding a result
  const filtered = tab === "chats" ? false : space !== "" || (tab === "topics" ? kind !== "" : dated);

  return (
    <div className="flex flex-col gap-5 w-full max-w-[880px]">
      <PageHeader title="Search" intro="Find people, topics, memories, documents, saved items and your chats.">
        <div className="field flex items-center gap-2 h-11 px-3 mt-3 w-full">
          <MagnifyingGlassIcon weight="duotone" size={18} color="var(--ink-dim)" aria-hidden />
          <input
            // a search opened from elsewhere arrives with its query: typing starts where it ends
            autoFocus
            type="search"
            aria-label="Search your memory"
            placeholder="A name, a word, or a question"
            className="flex-1 min-w-0 bg-transparent outline-none text-[15px]"
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
          />
          {typed && (
            <Tooltip label="Clear search">
              <button type="button" aria-label="Clear search" className="btn btn-ghost btn-sm -mr-1.5 w-6 px-0" onClick={() => setTyped("")}>
                <XIcon size={16} aria-hidden />
              </button>
            </Tooltip>
          )}
        </div>
        <div className="tabs mt-3" role="tablist" aria-label="Show">
          {TABS.map((t) => (
            <button key={t.id} role="tab" aria-selected={tab === t.id} className="tab" onClick={() => set({ in: t.id === "all" ? "" : t.id })}>
              {t.label}
            </button>
          ))}
        </div>
      </PageHeader>

      {tab === "chats" ? (
        <p className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
          Your own chats, by title and by what was said. Only you can see them.
        </p>
      ) : (
      <div className="flex flex-wrap items-center gap-2">
        <Select
          aria-label="Memory space"
          className="h-9 text-[13px] w-44"
          value={space}
          onChange={(v) => set({ space: v })}
          options={[{ value: "", label: "All spaces" }, ...vaults.map((v) => ({ value: v.id, label: v.is_default ? "Personal" : v.name }))]}
        />
        {tab === "topics" && (
          <Select
            aria-label="Kind"
            className="h-9 text-[13px] w-44"
            value={kind}
            onChange={(v) => set({ kind: v })}
            options={[{ value: "", label: "Any kind" }, ...kinds.map((k) => ({ value: k, label: kindWord(k) }))]}
          />
        )}
        {tab !== "topics" && (
          <Select
            aria-label="Date"
            className="h-9 text-[13px] w-44"
            value={when}
            onChange={(v) => set({ when: v, from: "", to: "" })}
            options={WHEN}
          />
        )}
        {tab !== "topics" && when === "custom" && (
          <>
            <input type="date" aria-label="From" className="field h-9 px-2.5 text-[13px]" value={isDay(from) ? from : ""} max={isDay(to) ? to : day(new Date())} onChange={(e) => set({ from: e.target.value })} />
            <input type="date" aria-label="To" className="field h-9 px-2.5 text-[13px]" value={isDay(to) ? to : ""} min={isDay(from) ? from : undefined} max={day(new Date())} onChange={(e) => set({ to: e.target.value })} />
          </>
        )}
        {filtered && (
          <button type="button" className="btn btn-ghost btn-sm" onClick={() => set({ space: "", kind: "", when: "", from: "", to: "" })}>
            Clear filters
          </button>
        )}
      </div>
      )}

      {!searching ? (
        <EmptyState title="Type 2 or more letters.">Search reads names, the text of every memory, uploaded documents, items saved from your connected sources and your chats.</EmptyState>
      ) : failed ? (
        <ErrorLine
          error={failure(failed.error, "The search could not run.")}
          action={
            <button type="button" className="btn btn-sm" onClick={() => shown.forEach((x) => x.isError && x.refetch())}>
              Try again
            </button>
          }
        />
      ) : loading ? (
        <LoadingSkeleton label="Searching" layout="rows" rows={6} />
      ) : nothing ? (
        <EmptyState
          title={`Nothing matches “${q}”.`}
          action={
            filtered ? (
              <button type="button" className="btn btn-sm" onClick={() => set({ space: "", kind: "", when: "", from: "", to: "" })}>
                Search without filters
              </button>
            ) : undefined
          }
        >
          {filtered ? "The filters above may be hiding it." : "Try a shorter word, or a person's or file's name."}
        </EmptyState>
      ) : (
        <div className="flex flex-col gap-7" aria-busy={shown.some((x) => x.isFetching)}>
          {memories.data?.incomplete && showMemories && (
            <p role="status" className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
              Part of the memory search did not finish, so some memories may be missing. Search again in a moment.
            </p>
          )}
          {showTopics && topicRows.length > 0 && (
            <Group
              title="People & topics"
              count={topicTotal}
              more={preview && topicRows.length > PREVIEW ? () => set({ in: "topics" }) : undefined}
              next={!preview && topics.hasNextPage ? () => topics.fetchNextPage() : undefined}
              busy={topics.isFetchingNextPage}
            >
              {(preview ? topicRows.slice(0, PREVIEW) : topicRows).map((e) => (
                <TopicRow key={e.id} hit={e} space={spaceName(e.vault)} words={words} />
              ))}
            </Group>
          )}
          {showMemories && memoryRows.length > 0 && (
            <Group
              title="Memories"
              more={preview && memoryRows.length > PREVIEW ? () => set({ in: "memories" }) : undefined}
              next={!preview && memories.data?.full && memoryLimit < MEMORIES_MAX ? () => setMemoryLimit(MEMORIES_MAX) : undefined}
              busy={memories.isFetching}
            >
              {(preview ? memoryRows.slice(0, PREVIEW) : memoryRows).map((m) => (
                <MemoryRow key={m.id} hit={m} space={spaceName(m.vault) ?? m.vaultName} words={words} />
              ))}
            </Group>
          )}
          {showItems && itemRows.length > 0 && (
            <Group
              title="Documents and saved items"
              more={preview && itemRows.length > PREVIEW ? () => set({ in: "items" }) : undefined}
              next={!preview && items.hasNextPage ? () => items.fetchNextPage() : undefined}
              busy={items.isFetchingNextPage}
            >
              {(preview ? itemRows.slice(0, PREVIEW) : itemRows).map((h) => (
                <ItemRow key={h.id} hit={h} words={words} />
              ))}
            </Group>
          )}
          {showChats && chatRows.length > 0 && (
            <Group
              title="Chats"
              count={chatTotal}
              more={preview && chatRows.length > PREVIEW ? () => set({ in: "chats" }) : undefined}
              next={!preview && chatTotal > chatRows.length && chatLimit < CHATS_MAX ? () => setChatLimit(CHATS_MAX) : undefined}
              busy={chats.isFetching}
            >
              {(preview ? chatRows.slice(0, PREVIEW) : chatRows).map((c) => (
                <ChatRow key={c.id} hit={c} words={words} />
              ))}
            </Group>
          )}
          {tab === "all" && (dated || space !== "") && (
            <p className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
              {[dated && "People and topics have no date, so they are left out while a date is set.", space !== "" && "Chats are in no memory space, so they are left out while one is picked."]
                .filter(Boolean)
                .join(" ")}
            </p>
          )}
        </div>
      )}
    </div>
  );
}

function Group({ title, count, more, next, busy, children }: { title: string; count?: number; more?: () => void; next?: () => void; busy?: boolean; children: React.ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <div className="flex items-baseline justify-between gap-3">
        <h2 className="text-[13px] font-medium" style={{ color: "var(--ink-dim)" }}>
          {title}
          {count !== undefined && <span className="font-normal"> · {count.toLocaleString()}</span>}
        </h2>
        {more && (
          <button type="button" className="btn btn-ghost btn-sm" onClick={more}>
            See all
          </button>
        )}
      </div>
      <ul className="ledger overflow-hidden">{children}</ul>
      {next && (
        <div>
          <button type="button" className="btn btn-sm" disabled={busy} onClick={next}>
            {busy ? "Loading…" : "Show more"}
          </button>
        </div>
      )}
    </section>
  );
}

const ROW = "flex flex-col gap-0.5 px-4 py-3 hover:bg-(--surface-raised) focus-visible:bg-(--surface-raised)";
const ROW_LI = "border-b last:border-b-0 border-(--border)";
const META = "flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px]";

function TopicRow({ hit, space, words }: { hit: TopicHit; space: string | null; words: string[] }) {
  return (
    <li className={ROW_LI}>
      <Link href={entityHref(hit.id, hit.kind, hit.vault)} className={ROW}>
        <span className="text-[14px] font-medium truncate" style={{ color: "var(--ink)" }}>
          <Highlight text={hit.name} words={words} />
        </span>
        {hit.summary && (
          <span className="text-[13px] line-clamp-2" style={{ color: "var(--ink-dim)" }}>
            <Highlight text={hit.summary} words={words} />
          </span>
        )}
        <span className={META} style={{ color: "var(--ink-dim)" }}>
          <span>{kindWord(hit.kind)}</span>
          {space && <span className="space-chip">{space}</span>}
        </span>
      </Link>
    </li>
  );
}

function MemoryRow({ hit, space, words }: { hit: MemoryResult; space: string; words: string[] }) {
  const date = shortDate(hit.date);
  const body = (
    <>
      <span className="text-[14px] line-clamp-3" style={{ color: "var(--ink)" }}>
        <Highlight text={hit.text} words={words} />
      </span>
      <span className={META} style={{ color: "var(--ink-dim)" }}>
        {hit.entityName && <span className="truncate max-w-[32ch]">{hit.entityName}</span>}
        {space && <span className="space-chip">{space}</span>}
        {date && <span>{date}</span>}
      </span>
    </>
  );
  return (
    <li className={ROW_LI}>
      {hit.entity ? (
        // the table an entity id starts with says which inspector opens it
        <Link href={entityHref(hit.entity, hit.entity.split(":")[0], hit.vault, hit.id)} className={ROW}>
          {body}
        </Link>
      ) : (
        <div className="flex flex-col gap-0.5 px-4 py-3">{body}</div>
      )}
    </li>
  );
}

function ItemRow({ hit, words }: { hit: ToolHit; words: string[] }) {
  const date = shortDate(hit.occurred_at);
  const external = !hit.document && !!hit.url;
  const body = (
    <>
      <span className="flex items-center gap-1.5 text-[14px] font-medium" style={{ color: "var(--ink)" }}>
        <span className="truncate">
          <Highlight text={hit.title || hit.snippet} words={words} />
        </span>
        {external && <ArrowSquareOutIcon size={14} aria-label="Opens in a new tab" className="shrink-0" style={{ color: "var(--ink-dim)" }} />}
      </span>
      {hit.title && hit.snippet && (
        <span className="text-[13px] line-clamp-2" style={{ color: "var(--ink-dim)" }}>
          <Highlight text={hit.snippet} words={words} />
        </span>
      )}
      <span className={META} style={{ color: "var(--ink-dim)" }}>
        <span className="truncate max-w-[40ch]">{hit.document ? hit.document.filename : hit.source}</span>
        {date && <span>{date}</span>}
      </span>
    </>
  );
  return (
    <li className={ROW_LI}>
      {external ? (
        <a href={hit.url!} target="_blank" rel="noopener noreferrer" className={ROW}>
          {body}
        </a>
      ) : (
        <Link href={hit.document ? documentHref(hit.document) : `/connectors/${hit.source}`} className={ROW}>
          {body}
        </Link>
      )}
    </li>
  );
}

function ChatRow({ hit, words }: { hit: ChatHit; words: string[] }) {
  const date = shortDate(hit.matched_at ?? hit.updated_at);
  return (
    <li className={ROW_LI}>
      <Link href={`/chat?thread=${encodeURIComponent(hit.id)}`} className={ROW}>
        <span className="text-[14px] font-medium truncate" style={{ color: "var(--ink)" }}>
          <Highlight text={hit.title} words={words} />
        </span>
        {hit.snippet && (
          <span className="text-[13px] line-clamp-2" style={{ color: "var(--ink-dim)" }}>
            <Highlight text={hit.snippet} words={words} />
          </span>
        )}
        <span className={META} style={{ color: "var(--ink-dim)" }}>
          {hit.snippet && <span>{hit.role === "assistant" ? "In a reply" : "You wrote"}</span>}
          {date && <span>{date}</span>}
        </span>
      </Link>
    </li>
  );
}
