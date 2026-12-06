"use client";

import ErrorLine, { failure } from "@/components/ErrorLine";
import LoadingSkeleton from "@/components/ui/LoadingSkeleton";
import type { BackupStatus } from "@/lib/gen";
import { useBackupStatus } from "@/lib/queries/settings";
import { CopyField, PanelHead, StatusLine, relativeTime, type Tone } from "./shared";

import { PRODUCT_NAME } from "@/lib/brand";

const HOUR = 3_600_000;
/** A nightly backup older than this missed a night. */
const LATE_AFTER = 36 * HOUR;

const time = (iso?: string | null) => (iso ? new Date(iso).getTime() : NaN);
const when = (iso: string) => new Date(iso).toLocaleString(undefined, { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });

function size(kb: number): string {
  if (kb < 1024) return `${kb.toLocaleString()} KB`;
  const mb = kb / 1024;
  return mb < 1024 ? `${mb.toFixed(mb < 10 ? 1 : 0)} MB` : `${(mb / 1024).toFixed(1)} GB`;
}

/** The one-line verdict: which of the states the backups are in, in words. */
function verdict(s: BackupStatus): { tone: Tone; words: string } {
  const ok = time(s.last_ok_at);
  const failed = time(s.last_failed_at);
  if (!Number.isNaN(failed) && (Number.isNaN(ok) || failed > ok)) return { tone: "critical", words: `Last backup failed · ${relativeTime(s.last_failed_at ?? null)}` };
  if (Number.isNaN(ok)) return { tone: "off", words: "No backup yet" };
  if (Date.now() - ok > LATE_AFTER) return { tone: "warning", words: `Last backup ${relativeTime(s.last_ok_at ?? null)}` };
  return { tone: "good", words: `Last backup ${relativeTime(s.last_ok_at ?? null)}` };
}

/* The backup service writes one small status file (times, sizes and counts, never the backups or their
   key) to a volume this server can read. When there is no file, the page says it cannot tell instead of
   claiming a backup ran. */
export function BackupsSection() {
  const query = useBackupStatus();
  const status = query.data;

  if (query.isError) return <ErrorLine error={failure(query.error, "Could not load the backup status.", " Reload the page to try again.")} />;
  if (!status) return <LoadingSkeleton label="Loading backup status" rows={3} />;
  if (!status.reporting) return <NotReporting />;

  const { tone, words } = verdict(status);
  const failedLast = tone === "critical";
  const zone = status.tz || "UTC";
  return (
    <div className="flex flex-col gap-5">
      <PanelHead title="Backups" status={<StatusLine tone={tone}>{words}</StatusLine>}>
        {PRODUCT_NAME} saves an encrypted copy of everything every night at 03:00 ({zone} time).
      </PanelHead>

      <dl className="ledger hairline-rows max-w-[560px] text-[14px]">
        <Row label="Last backup">
          {status.last_ok_at ? (
            <>
              {when(status.last_ok_at)}
              {status.last_ok_kb != null && <span style={{ color: "var(--ink-dim)" }}> · {size(status.last_ok_kb)}</span>}
            </>
          ) : (
            "None yet. The first one runs at 03:00."
          )}
        </Row>
        {status.last_failed_at && (
          <Row label="Last failure">
            {when(status.last_failed_at)}
            {!failedLast && <span style={{ color: "var(--ink-dim)" }}> · a later backup worked</span>}
          </Row>
        )}
        {status.kept != null && (
          <Row label="Backups kept">
            {status.kept.toLocaleString()}
            {status.keep_daily != null && status.keep_weekly != null && (
              <span style={{ color: "var(--ink-dim)" }}>
                {" "}
                · the last {status.keep_daily} nights and {status.keep_weekly} weeks
              </span>
            )}
          </Row>
        )}
        <Row label="Backup key">{status.key === "volume" ? "Stored beside the backups" : "Set in the server's .env file"}</Row>
      </dl>

      {failedLast && (
        <div className="flex flex-col gap-2 max-w-[560px]">
          <span className="text-[14px] font-medium">To see why it failed, run this on the server</span>
          <CopyField value="docker compose logs --tail 50 backup" />
          <p className="text-[13px]" style={{ color: "var(--ink-dim)" }}>
            The service tries again at 03:00. To try now: <code className="font-mono">docker compose exec backup eunomia-backup now</code>
          </p>
        </div>
      )}

      {status.key === "volume" && (
        <div className="flex flex-col gap-2 max-w-[560px]">
          <span className="text-[14px] font-medium">Copy the backup key somewhere safe</span>
          <p className="text-[13px] max-w-[68ch]" style={{ color: "var(--ink-dim)" }}>
            The key was generated on this server and sits in the same volume as the backups, so losing the volume loses both. Show it with
            this command, keep a copy off this machine, then set it as BACKUP_ENCRYPTION_KEY in .env.
          </p>
          <CopyField value="docker compose exec backup cat /backups/.backup-key" />
        </div>
      )}

      <p className="text-[13px] max-w-[68ch]" style={{ color: "var(--ink-dim)" }}>
        Backups stay on this server until you copy them elsewhere. Without the backup key they can&apos;t be read.
      </p>
      <HowItWorks />
    </div>
  );
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex flex-wrap items-baseline gap-x-4 gap-y-0.5 px-4 py-2.5">
      <dt className="w-32 shrink-0 text-[13px]" style={{ color: "var(--ink-dim)" }}>
        {label}
      </dt>
      <dd className="flex-1 min-w-0">{children}</dd>
    </div>
  );
}

function HowItWorks() {
  return (
    <a href="https://github.com/Cashara-io/cupel/blob/main/INSTALLATION.md#backups" target="_blank" rel="noopener noreferrer" className="link text-[13px] self-start">
      How backups and restores work
    </a>
  );
}

/* No status file: the backup service is stopped, or this server's docker-compose.yml is older than the
   status volume. Either way there is no evidence a backup ran, so the page does not claim one. */
function NotReporting() {
  return (
    <div className="flex flex-col gap-5">
      <PanelHead title="Backups" status={<StatusLine tone="off">Can&apos;t check from here</StatusLine>}>
        The backup service has not reported, so {PRODUCT_NAME} can&apos;t tell you when the last backup ran. It reports once it is running
        on this release.
      </PanelHead>
      <div className="flex flex-col gap-2 max-w-[560px]">
        <span className="text-[14px] font-medium">To check the last backup, run this on the server</span>
        <CopyField value="docker compose logs backup" />
      </div>
      <p className="text-[13px] max-w-[68ch]" style={{ color: "var(--ink-dim)" }}>
        When it runs, the backup service saves an encrypted copy every night at 03:00, server time. Keep the backup key somewhere off
        this machine: without it the backups can&apos;t be read.
      </p>
      <HowItWorks />
    </div>
  );
}
