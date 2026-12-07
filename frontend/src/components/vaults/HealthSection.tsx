"use client";

// What in one space needs attention, read from the stored health report (the server never scans for
// this). One row per check with its total, folded until opened; entity examples link to the entity.
import Link from "next/link";
import { useId, useState, type ReactNode } from "react";
import { CaretDownIcon } from "@phosphor-icons/react/ssr";
import ErrorLine, { failure } from "@/components/ErrorLine";
import LoadingSkeleton from "@/components/ui/LoadingSkeleton";
import type { DuplicateCheck, EntityCheck, HealthReport, MissingLinkCheck, MissingLinkExample, PairEntity, RecordsCheck } from "@/lib/gen";
import { useAddRelation } from "@/lib/queries/entities";
import { useVaultHealth, vaultKeys } from "@/lib/queries/vaults";
import { useQueryClient } from "@tanstack/react-query";
import type { Vault } from "@/lib/types";
import { DetailSection, ICON, ago } from "./bits";

const number = new Intl.NumberFormat("en-AU");

const entityHref = (id: string, vault: string) => `/entities?id=${encodeURIComponent(id)}&vault=${encodeURIComponent(vault)}`;

/** A total that stopped counting at its cap reads "10,000+". */
const count = (n: number, capped: boolean) => `${number.format(n)}${capped ? "+" : ""}`;

/** True when every check came back empty: the report has nothing to show. */
export function allClear(r: HealthReport): boolean {
  const s = r.structural;
  return (
    (r.no_links?.total ?? 0) === 0 &&
    (r.thin?.total ?? 0) === 0 &&
    (r.stuck_summary?.total ?? 0) === 0 &&
    (r.missing_link?.total ?? 0) === 0 &&
    (r.likely_duplicate?.total ?? 0) === 0 &&
    (s?.dangling_memories.count ?? 0) === 0 &&
    (s?.misfiled_memories.count ?? 0) === 0 &&
    (s?.dangling_relations.count ?? 0) === 0 &&
    !s?.change_log.behind
  );
}

export default function HealthSection({ vault }: { vault: Vault }) {
  const query = useVaultHealth(vault.id);
  const report = query.data;
  const checked = report?.status === "ready" ? ago(report.computed_at ?? null) : null;
  return (
    <DetailSection title="Health" aside={checked && <span className="label">Checked {checked}</span>}>
      {query.isError && <ErrorLine error={failure(query.error, "Could not load the health report for this space.")} />}
      {!report && !query.isError && <LoadingSkeleton label="Loading health report" rows={2} />}
      {report?.status === "pending" && (
        <p role="status" className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
          Checking this space…
        </p>
      )}
      {report?.status === "ready" && allClear(report) && (
        <div role="status" className="flex flex-col gap-1">
          <p className="text-[14px]">Nothing needs attention</p>
          {report.stuck_summary?.note && (
            <p className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
              {report.stuck_summary.note}
            </p>
          )}
        </div>
      )}
      {report?.status === "ready" && !allClear(report) && (
        <ul className="hairline-rows" aria-label="Health checks">
          <EntityRow
            label="No links"
            hint="People and topics with nothing connected to them, so impact and what-if answers cannot follow them."
            check={report.no_links}
            vault={vault.id}
          />
          <EntityRow label="Thin" hint="One fact and nothing else: no links and no properties." check={report.thin} vault={vault.id} />
          <EntityRow
            label="Stuck summaries"
            hint="A summary that is out of date, or five or more facts and no summary."
            check={report.stuck_summary}
            vault={vault.id}
          />
          <MissingLinkRow check={report.missing_link} vault={vault.id} />
          <DuplicateRow check={report.likely_duplicate} vault={vault.id} />
          <RecordsRow label="Memories with no entity" hint="Memories whose person or topic is gone." check={report.structural?.dangling_memories} />
          <RecordsRow label="Memories in the wrong space" hint="Filed here, but their person or topic lives in another space." check={report.structural?.misfiled_memories} />
          <RecordsRow label="Relations with a missing end" hint="Links with one side deleted." check={report.structural?.dangling_relations} />
          <ChangeLogRow report={report} />
        </ul>
      )}
    </DetailSection>
  );
}

/** A row: its name, its total at the right, and what it found folded below when there is anything to see. */
function Row({ label, hint, total, note, children }: { label: string; hint: string; total: string; note?: string | null; children?: ReactNode }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const expandable = !!children;
  const head = (
    <>
      <span className="flex-1 min-w-0 flex flex-col text-left">
        <span className="text-[14px] font-medium">{label}</span>
        <span className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
          {note ?? hint}
        </span>
      </span>
      <span className="text-[14px] tabular-nums text-right shrink-0">{total}</span>
      {expandable && (
        <CaretDownIcon {...ICON} aria-hidden className="shrink-0" style={{ color: "var(--ink-dim)", transform: open ? "rotate(180deg)" : undefined }} />
      )}
    </>
  );
  return (
    <li className="py-2">
      {expandable ? (
        <button type="button" aria-expanded={open} aria-controls={id} onClick={() => setOpen((o) => !o)} className="w-full flex items-center gap-3 min-h-11 rounded-[10px]">
          {head}
        </button>
      ) : (
        <div className="w-full flex items-center gap-3 min-h-11">{head}</div>
      )}
      {expandable && (
        <div id={id} hidden={!open} className="pt-1 pl-1">
          {open && children}
        </div>
      )}
    </li>
  );
}

function EntityRow({ label, hint, check, vault }: { label: string; hint: string; check?: EntityCheck | null; vault: string }) {
  if (!check) return null;
  const more = check.total - check.examples.length;
  return (
    <Row label={label} hint={hint} total={number.format(check.total)} note={check.note}>
      {check.examples.length > 0 && (
        <ul className="flex flex-col gap-1" aria-label={`${label}: examples`}>
          {check.examples.map((e) => (
            <li key={e.id} className="flex items-baseline gap-2 min-w-0 text-[14px]">
              <Link className="link truncate" href={entityHref(e.id, vault)}>
                {e.name}
              </Link>
              <span className="text-[12px] shrink-0" style={{ color: "var(--ink-dim)" }}>
                {e.kind}
              </span>
            </li>
          ))}
          {more > 0 && (
            <li className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
              and {number.format(more)} more
            </li>
          )}
        </ul>
      )}
    </Row>
  );
}

/** Record ids are shown as text: a memory or relation has no page of its own to link to. */
function RecordsRow({ label, hint, check }: { label: string; hint: string; check?: RecordsCheck | null }) {
  if (!check) return null;
  return (
    <Row label={label} hint={hint} total={count(check.count, check.capped)}>
      {check.ids.length > 0 && (
        <ul className="flex flex-col gap-1" aria-label={`${label}: records`}>
          {check.ids.map((id) => (
            <li key={id} className="text-[13px] break-all font-mono">
              {id}
            </li>
          ))}
          {check.capped && (
            <li className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
              The list stops at {number.format(check.count)}. Ask an owner to run a repair and check again for more.
            </li>
          )}
        </ul>
      )}
    </Row>
  );
}

function ChangeLogRow({ report }: { report: HealthReport }) {
  const log = report.structural?.change_log;
  if (!log) return null;
  return (
    <Row
      label="Change log counter"
      hint="Its counter is behind the log, so the next change would fail to save."
      total={log.behind ? "Behind" : "OK"}
      note={log.behind ? `The change log counter (${log.counter}) is behind the log (${log.top}).` : undefined}
    />
  );
}

function EntityLink({ entity, vault }: { entity: PairEntity; vault: string }) {
  return (
    <Link className="link" href={entityHref(entity.id, vault)}>
      {entity.name}
    </Link>
  );
}

/** A fact names an entity its subject is not linked to. Linking is the person's act, one pair at a time. */
function MissingLinkRow({ check, vault }: { check?: MissingLinkCheck | null; vault: string }) {
  if (!check) return null;
  const more = check.total - check.examples.length;
  return (
    <Row
      label="Missing links"
      hint="A fact names something its subject is not linked to."
      total={count(check.total, check.capped)}
      note={check.skipped_names > 0 ? `${number.format(check.skipped_names)} names left out: too many facts use them.` : undefined}
    >
      {check.examples.length > 0 && (
        <ul className="flex flex-col gap-3" aria-label="Missing links: examples">
          {check.examples.map((e) => (
            <MissingLinkItem key={`${e.from.id}-${e.to.id}`} example={e} vault={vault} />
          ))}
          {more > 0 && (
            <li className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
              and {number.format(more)} more
            </li>
          )}
        </ul>
      )}
    </Row>
  );
}

function MissingLinkItem({ example, vault }: { example: MissingLinkExample; vault: string }) {
  const [open, setOpen] = useState(false);
  const [label, setLabel] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const id = useId();
  const add = useAddRelation();
  const qc = useQueryClient();
  const submit = async () => {
    const trimmed = label.trim();
    if (!trimmed) {
      setProblem("Say how they are related, for example works with.");
      return;
    }
    setProblem(null);
    try {
      await add.mutateAsync({ id: example.from.id, to_id: example.to.id, label: trimmed });
      await qc.invalidateQueries({ queryKey: vaultKeys.health(vault) });
    } catch (e) {
      setProblem(failure(e, "Could not link them.").message);
    }
  };
  return (
    <li className="flex flex-col gap-1 min-w-0">
      <p className="text-[14px]">
        <EntityLink entity={example.from} vault={vault} /> mentions <EntityLink entity={example.to} vault={vault} />
      </p>
      <p className="text-[13px] break-words" style={{ color: "var(--ink-dim)" }}>
        {example.fact.text}
      </p>
      {!open && (
        <div>
          <button type="button" className="btn btn-sm" onClick={() => setOpen(true)}>
            Link them
          </button>
        </div>
      )}
      {open && (
        <form
          className="flex flex-col gap-1.5"
          noValidate
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <label htmlFor={id} className="text-[13px] font-medium">
            How is {example.from.name} related to {example.to.name}?
          </label>
          <div className="flex flex-wrap items-center gap-2">
            <input
              id={id}
              className="field h-10 px-3 text-[14px] flex-1 min-w-[200px]"
              placeholder="works with, supplies, part of…"
              value={label}
              aria-invalid={!!problem || undefined}
              onChange={(e) => {
                setLabel(e.target.value);
                setProblem(null);
              }}
              style={problem ? { borderColor: "var(--critical)" } : undefined}
            />
            <button type="submit" className="btn btn-primary btn-sm" disabled={add.isPending}>
              {add.isPending ? "Linking…" : "Link"}
            </button>
            <button type="button" className="btn btn-ghost btn-sm" onClick={() => setOpen(false)}>
              Cancel
            </button>
          </div>
          {problem && (
            <p role="alert" className="text-[13px]" style={{ color: "var(--critical)" }}>
              {problem}
            </p>
          )}
        </form>
      )}
    </li>
  );
}

/** Two entities of one kind that read as the same thing. No merge here: merging deletes an entity and stays where it is. */
function DuplicateRow({ check, vault }: { check?: DuplicateCheck | null; vault: string }) {
  if (!check) return null;
  const more = check.total - check.examples.length;
  return (
    <Row label="Likely duplicates" hint="Two entities of one kind with the same or overlapping names." total={count(check.total, check.capped)}>
      {check.examples.length > 0 && (
        <ul className="flex flex-col gap-1" aria-label="Likely duplicates: examples">
          {check.examples.map((e) => (
            <li key={`${e.left.id}-${e.right.id}`} className="flex items-baseline gap-2 min-w-0 text-[14px]">
              <EntityLink entity={e.left} vault={vault} />
              <span style={{ color: "var(--ink-dim)" }}>and</span>
              <EntityLink entity={e.right} vault={vault} />
              <span className="text-[12px] shrink-0" style={{ color: "var(--ink-dim)" }}>
                {e.left.kind}
              </span>
            </li>
          ))}
          {more > 0 && (
            <li className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
              and {number.format(more)} more
            </li>
          )}
        </ul>
      )}
    </Row>
  );
}
