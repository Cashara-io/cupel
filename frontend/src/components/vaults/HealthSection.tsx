"use client";

// What in one space needs attention, read from the stored health report (the server never scans for
// this). One row per check with its total, folded until opened; entity examples link to the entity.
import Link from "next/link";
import { useId, useState, type ReactNode } from "react";
import { CaretDownIcon } from "@phosphor-icons/react/ssr";
import ErrorLine, { failure } from "@/components/ErrorLine";
import LoadingSkeleton from "@/components/ui/LoadingSkeleton";
import type { EntityCheck, HealthReport, RecordsCheck } from "@/lib/gen";
import { useVaultHealth } from "@/lib/queries/vaults";
import type { Vault } from "@/lib/types";
import { DetailSection, ICON, ago } from "./bits";

const number = new Intl.NumberFormat("en-AU");

/** True when every check came back empty: the report has nothing to show. */
export function allClear(r: HealthReport): boolean {
  const s = r.structural;
  return (
    (r.no_links?.total ?? 0) === 0 &&
    (r.thin?.total ?? 0) === 0 &&
    (r.stuck_summary?.total ?? 0) === 0 &&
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
              <Link className="link truncate" href={`/entities?id=${encodeURIComponent(e.id)}&vault=${encodeURIComponent(vault)}`}>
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
    <Row label={label} hint={hint} total={`${number.format(check.count)}${check.capped ? "+" : ""}`}>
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
