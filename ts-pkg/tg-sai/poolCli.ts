import { join } from "node:path"
import type { Command } from "commander"
import { CUSTODY_USER_ID } from "./custodyWorker"
import { POOL_HOLD_GROUPS, REGISTER_ALERT_MS } from "./poolFiller"
import type { PoolCloud } from "./poolFiller"
import { configDir } from "./profiles"
import { CliProvisionCloud } from "./provisioningCloud"
import { withAccountLock } from "./provisioningRuntime"
import {
  backgroundPacing,
  BackgroundQueue,
  spacedAfterMs,
} from "./state/background"
import { openStateDb, stateDbPath } from "./state/db"
import { HoldStore } from "./state/holds"
import { PoolJournal } from "./state/pool"
import type { PoolFill } from "./state/pool"

/**
 * Retires the open pool fill `ref`, so the filler starts new fills again,
 * and tells Deal Desk with `pool-fail` stage `other`, error
 * `operator_retired` (pool contract), which retires the chat there. Sent
 * for every `failed` fill, since the filler's own report was best effort,
 * and for an `active` fill that has a chat. The Telegram chat is left as
 * it is. Without `run` it only returns the record.
 */
export async function retirePoolFill(params: {
  journal: PoolJournal
  cloud: Pick<PoolCloud, "poolFail">
  ref: string
  run: boolean
  nowMs?: number
}): Promise<{ dryRun: boolean; fill: PoolFill; reported: boolean }> {
  const fill = params.journal.get(params.ref)
  if (!fill) throw new Error("No pool fill with that ref")
  if (fill.status !== "active" && fill.status !== "failed")
    throw new Error(`Pool fill is already ${fill.status}`)
  if (!params.run) return { dryRun: true, fill, reported: false }
  let reported = false
  if (fill.status === "failed" || fill.chatId !== null) {
    await params.cloud.poolFail({
      accountId: String(fill.accountId),
      ...(fill.chatId !== null ? { chatId: String(fill.chatId) } : {}),
      stage: "other",
      error: "operator_retired",
      floodWaitS: null,
    })
    reported = true
  }
  const retired = params.journal.update(
    fill.ref,
    { status: "retired" },
    params.nowMs ?? Date.now(),
  )
  return { dryRun: false, fill: retired, reported }
}

/** A pending background member queued this long ago is reported stalled. */
export const BACKGROUND_STALL_MS = 24 * 60 * 60 * 1000

/**
 * The background queue as `pool status` shows it: pending members, the
 * next due time, and `stalled` when the oldest pending member has waited
 * `BACKGROUND_STALL_MS` or more. Rows not yet due never block filling.
 */
export function backgroundView(
  queue: Pick<BackgroundQueue, "summary" | "oldestPendingMs">,
  nowMs: number,
): {
  pending: number
  nextAt: string | null
  oldestPendingAt: string | null
  stalled: boolean
} {
  const { pending, nextAtMs } = queue.summary()
  const oldest = queue.oldestPendingMs()
  return {
    pending,
    nextAt:
      pending && nextAtMs !== null ? new Date(nextAtMs).toISOString() : null,
    oldestPendingAt: oldest === null ? null : new Date(oldest).toISOString(),
    stalled: oldest !== null && nowMs - oldest >= BACKGROUND_STALL_MS,
  }
}

/**
 * Alerts for an open fill: `register_retrying` once Deal Desk registration
 * has been retrying for `REGISTER_ALERT_MS` or longer.
 */
export function poolAlerts(
  fill: PoolFill | null,
  nowMs: number,
): { alert: "register_retrying"; since: string }[] {
  const since = fill?.registerRetrySinceMs ?? null
  return since !== null && nowMs - since >= REGISTER_ALERT_MS
    ? [{ alert: "register_retrying", since: new Date(since).toISOString() }]
    : []
}

/** Local timing gates for a new fill. An open fill has its own retry state. */
export function poolFillTiming(input: {
  accountId: number
  open: PoolFill | null
  journal: Pick<PoolJournal, "nextFillMs">
  queue: Pick<BackgroundQueue, "lastAddMs">
  holds: Pick<HoldStore, "activeHolds">
  pacing: Parameters<typeof spacedAfterMs>[1]
  nowMs: number
}): {
  nextFillAt: string | null
  nextFillReason?: "open_fill_retry" | "open_fill" | "blocked_fill"
} {
  const { accountId, open, journal, queue, holds, pacing, nowMs } = input
  if (open) {
    const nextFillReason =
      open.status === "failed"
        ? "blocked_fill"
        : open.nextAttemptMs > nowMs
          ? "open_fill_retry"
          : "open_fill"
    return { nextFillAt: null, nextFillReason }
  }
  const holdEnd = holds
    .activeHolds(accountId, nowMs)
    .find((hold) => POOL_HOLD_GROUPS.includes(hold.grp))?.untilMs
  const next = Math.max(
    journal.nextFillMs(accountId),
    spacedAfterMs(queue.lastAddMs(), pacing) ?? 0,
    holdEnd ?? 0,
  )
  return { nextFillAt: next > nowMs ? new Date(next).toJSON() : null }
}

/** `tg-sai pool status` and `tg-sai pool retire`. */
export function addPoolCommands(program: Command): void {
  const pool = program
    .command("pool")
    .description("Inspect and recover this host's deal chat pool fills")
  pool
    .command("status")
    .description("List recent pool fills from the local journal (read only)")
    .option("--account-id <id>", "Owner account", String(CUSTODY_USER_ID))
    .option("--limit <count>", "Fills to list", "20")
    .action((options: { accountId: string; limit: string }) => {
      const db = openStateDb(stateDbPath())
      const journal = new PoolJournal(db)
      try {
        const accountId = Number(options.accountId)
        const nowMs = Date.now()
        const queue = new BackgroundQueue(db)
        const holds = HoldStore.fromDb(db)
        const pacing = backgroundPacing()
        const status = db.transaction(() => {
          const open = journal.open(accountId)
          return {
            accountId: String(accountId),
            open,
            alerts: poolAlerts(open, nowMs),
            background: backgroundView(queue, nowMs),
            ...poolFillTiming({
              accountId,
              open,
              journal,
              queue,
              holds,
              pacing,
              nowMs,
            }),
            fills: journal.list(accountId, Number(options.limit)),
          }
        })()
        console.log(JSON.stringify(status, null, 2))
      } finally {
        journal.close()
      }
    })
  pool
    .command("retire")
    .description(
      "Retire a failed or stuck pool fill so filling resumes; needs the worker stopped",
    )
    .requiredOption("--ref <ref>", "Pool ref (8 hex) from pool status")
    .option("--run", "Retire it; without this only prints the record")
    .action(async (options: { ref: string; run?: boolean }) => {
      // The worker holds this lock while it runs, so nothing races the write.
      await withAccountLock(
        join(configDir(), "provisioning", "worker-service.lock"),
        async () => {
          const journal = new PoolJournal(openStateDb(stateDbPath()))
          try {
            const result = await retirePoolFill({
              journal,
              cloud: new CliProvisionCloud(),
              ref: options.ref,
              run: Boolean(options.run),
            })
            console.log(JSON.stringify(result, null, 2))
          } finally {
            journal.close()
          }
        },
      )
    })
}
