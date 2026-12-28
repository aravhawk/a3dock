// A3Dock watchdog. Runs on the Agent37 VM next to the T3 server and lets the VM sleep once no agent
// works and nobody used it for `sleepAfterSecs`. It lives here, not on the laptop, so machines
// finish their work and then sleep even when the laptop is closed.
//
// The VM cannot sleep itself (its own token can't call Agent37's API), but Agent37 sleeps an idle
// VM on its own: `auto_sleep`, after `idleTimeoutSecs` (300 at least) without traffic through
// its edge. Work on the VM is not traffic, so while the machine must stay up this watchdog sends
// some: a request to the VM's own keepalive URL (an unauthenticated public port, answered by a
// 204 on KEEPALIVE_PORT) every minute. To sleep, it stops.
//
// Before that it "drains": it publishes a manifest of the final orchestration state so the laptop
// proxy can keep answering T3 Code truthfully while the machine sleeps. The proxy captures it
// and acks; on the ack (or after a grace period, laptop gone) the machine is "drained": pings
// stop, the laptop (if running) sleeps it at once with Agent37's API, else auto-sleep does within
// idleTimeoutSecs + ~60 s. Any use meanwhile makes it active again. Memory survives a sleep, so a
// wake resumes this process where it was: a long gap between ticks says it slept.
//
// Work T3 runs at a set time (automations, ...) needs the VM awake: when it drains with some due,
// it asks Agent37 for a one-shot cron shortly before, which wakes the VM (only VMs made from a
// workspace template accept crons; the status says so, and the laptop then wakes it itself).

import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { readdirSync, readFileSync, renameSync, rmSync, statfsSync, statSync, writeFileSync } from "node:fs";
import { open } from "node:fs/promises";
import { timingSafeEqual } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { availableParallelism, homedir } from "node:os";
import { join } from "node:path";

const HOME = homedir();
const DIR = join(HOME, ".a3dock");
const CONFIG_PATH = join(DIR, "config.json");
// On disk, so it survives watchdog restarts (upgrades); a sleep ends it (see BOOT_ID).
const KEEP_AWAKE_PATH = join(DIR, "keep-awake-until");
const MAX_KEEP_AWAKE_MINUTES = 24 * 60;
// The wake cron this watchdog made, so a restarted one deletes it.
const CRON_PATH = join(DIR, "cron.json");
// boot.sh's copy of the AGENT37_* variables, for a watchdog started without them.
const AGENT37_ENV_PATH = join(DIR, "agent37.env");
// Test hook (tests/vm): a due time, ms since epoch, taken as if T3 had work due then.
const TEST_DUE_PATH = join(DIR, "test-next-due-at");
const DB_PATH = join(HOME, ".t3", "userdata", "statev2.sqlite");
const T3_ORIGIN = "http://127.0.0.1:3773";
// Overridable for running it off a VM (tests) only.
const PORT = Number(process.env.A3DOCK_WATCHDOG_PORT || 3774);
// Reachable without credentials through the VM's public port: it must serve nothing but GET /keepalive.
const KEEPALIVE_PORT = Number(process.env.A3DOCK_KEEPALIVE_PORT) || 3775;
const TICK_MS = 5_000;
// Agent37 counts a VM idle after idleTimeoutSecs without edge traffic; a ping a minute keeps it
// well inside the minimum of 300 s, a missed one or two included.
const PING_EVERY_MS = 60_000;
// The app's ack can take a poll, a capture of up to 12 s and the post. A miss only delays the
// sleep: drained without it, the app recaptures if it comes back meanwhile.
const DRAIN_GRACE_MS = 45_000;
// A tick that arrives this late means the VM was frozen: it slept and woke.
const RESUMED_GAP_MS = 30_000;
// The wake cron fires this long before work is due: a wake takes seconds, T3 needs a few more.
const CRON_LEAD_MS = 2 * 60_000;
// Agent37 refused crons for this VM (made from agent37-ubuntu itself): asked again only this rarely.
const CRON_UNSUPPORTED_RETRY_MS = 6 * 60 * 60_000;
const CRON_RETRY_MS = 60_000;
const STARTER_ORIGIN = (process.env.AGENT37_STARTER_API_ORIGIN || "https://www.agent37.com").replace(/\/+$/, "");

const config = JSON.parse(readFileSync(CONFIG_PATH, "utf8"));
const log = (...args) => console.log(new Date().toISOString(), ...args);

/**
 * draining: the manifest is published, waiting for the app's ack or the grace period; pings go on.
 * drained: pings stopped, the VM may sleep any moment; manifest still published.
 * @type {"active" | "draining" | "drained"}
 */
let phase = "active";
/** Last time anything held the machine up, CPU load included: the idle countdown starts here. */
let lastActivityAt = Date.now();
/** Last time an agent, the user or a keep-awake held it up: CPU load holds it only so long after. */
let lastUsedAt = Date.now();
/** Agent runs in flight (top-level threads and subagents), and runs waiting on a person. */
let working = { threads: 0, subagents: 0, waiting: 0 };
// T3 not answering: an agent might be mid-turn, so count it as working, but only this long, so a
// broken server cannot keep the machine billing.
const UNKNOWN_BUSY_MS = 30 * 60_000;
let unknownSince = 0;
// T3 boots after this watchdog: until it first answers it is starting, not failing, and no agent
// can be mid-turn on it.
let t3Answered = false;
const unknownBusy = () => unknownSince > 0 && Date.now() - unknownSince < UNKNOWN_BUSY_MS;
const agentsWorking = () => working.threads + working.subagents > 0;
const agentsBusy = () => agentsWorking() || unknownBusy();

/**
 * One busy check for the tick, "Sleep now" and the delete guard. A failure starts (or continues)
 * "can't tell".
 */
async function refreshWorking() {
  try {
    working = await checkWorking();
    unknownSince = 0;
    t3Answered = true;
  } catch (e) {
    working = { threads: 0, subagents: 0, waiting: 0 };
    if (t3Answered) unknownSince ||= Date.now();
    log(e.message);
  }
}
// A build or job started outside an agent turn (in the background, in a terminal) shows as CPU
// use; an idle dev server does not. Counted in cores, so a single-threaded build counts on any
// size, and smoothed over ~30s so a short spike doesn't count. It holds the machine up for at most
// CPU_HOLD_MS after the last use, so a busy dev server or a stray loop cannot keep it billing;
// longer jobs take a keep-awake.
const CPU_BUSY_CORES = 0.5;
const CPU_HOLD_MS = 30 * 60_000;
const CPU_COUNT = availableParallelism();
/** Cores in use. */
let cpuLoad = 0;
/** "Sleep now" was asked for: CPU load no longer holds the machine up, agents still do. */
let sleepRequested = false;
let cpuPrev = readCpu();
const cpuBusy = () => !sleepRequested && cpuLoad > CPU_BUSY_CORES && Date.now() - lastUsedAt < CPU_HOLD_MS;
const isBusy = () => agentsBusy() || cpuBusy();

/** Busy and total jiffies across all cores since boot, from /proc/stat. */
function readCpu() {
  const fields = readFileSync("/proc/stat", "utf8").split("\n")[0].trim().split(/\s+/).slice(1).map(Number);
  const idle = fields[3] + (fields[4] ?? 0);
  const total = fields.reduce((a, b) => a + b, 0);
  return { busy: total - idle, total };
}

function sampleCpu() {
  const now = readCpu();
  const total = now.total - cpuPrev.total;
  const usage = total > 0 ? ((now.busy - cpuPrev.busy) / total) * CPU_COUNT : 0;
  cpuPrev = now;
  cpuLoad = cpuLoad * 0.8 + usage * 0.2;
}
let manifest = null;
let drainStartedAt = 0;
/** When it was last drained; null while active or draining. */
let drainedAt = null;
/** The app acked this drain's manifest: no need to wait out the grace period. Only hold() clears it. */
let acked = false;
let lastTickAt = Date.now();
/** The last wake from a sleep this watchdog noticed, ms since epoch. */
let resumedAt = null;
/** "Keep awake": no sleeping before this (ms since epoch), working or not; Infinity = until stopped. */
// A sleep ends any hold: after a cold boot the stored one is void (new boot id), and the resume
// check in tick() ends it after a warm one.
const BOOT_ID = readFileSafe("/proc/sys/kernel/random/boot_id").trim();
const [storedUntil, storedBoot] = readFileSafe(KEEP_AWAKE_PATH).split(" ");
let keepAwakeUntil = storedBoot === BOOT_ID ? Number(storedUntil) || 0 : 0;
const keptAwake = () => Date.now() < keepAwakeUntil;

function readFileSafe(path) {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return "";
  }
}

/** null: until stopped; 0: off. */
function setKeepAwake(minutes) {
  keepAwakeUntil = minutes === null ? Infinity : minutes > 0 ? Date.now() + minutes * 60_000 : 0;
  writeFileSync(KEEP_AWAKE_PATH, `${keepAwakeUntil} ${BOOT_ID}`);
}

// Work T3 starts on its own at a set time: an automation, a webhook run it held back, an agent
// resuming after a usage limit. Due this soon, the machine waits for it instead of sleeping and
// waking again. Overdue this long, it is not coming (T3 runs due work within seconds), or the
// time stays behind in T3's rows after it ran.
const DUE_SOON_MS = 5 * 60_000;
const OVERDUE_MS = 2 * 60_000;
/** When T3 next starts work on its own, ms since epoch; null for never. A cron or A3Dock wakes the machine for it. */
let nextDueAt = null;
let rateLimitedUntil = null;
const dueSoon = () => nextDueAt !== null && nextDueAt - Date.now() < DUE_SOON_MS;

// Events only a person causes, from any client: T3 Code through A3Dock, but also a phone or
// another computer through T3 Connect, which A3Dock never sees.
const PERSON_EVENTS = [
  "thread.created",
  "thread.visit-recorded",
  "thread.visited",
  "thread.marked-unread",
  "thread.archived",
  "thread.unarchived",
  "thread.deleted",
  "thread.pinned",
  "thread.unpinned",
  "thread.pin-reordered",
  "thread.snoozed",
  "thread.unsnoozed",
  "thread.tags-updated",
  "thread.runtime-mode-updated",
  "thread.interaction-mode-updated",
  "thread.model-selection-updated",
];
/** Last orchestration event looked at; null until the first look. */
let eventCursor = null;

/**
 * Reads T3's database for the tick: sets `nextDueAt`, and says whether a person acted since the
 * last tick. A table this T3 version lacks has nothing due.
 */
function readT3State() {
  const db = new DatabaseSync(DB_PATH, { readOnly: true });
  try {
    const times = (sql) => {
      try {
        return db.prepare(sql).all().map((r) => (typeof r.t === "string" ? Date.parse(r.t) : r.t));
      } catch {
        return [];
      }
    };
    const recovering = `FROM orchestration_v2_projection_threads
      WHERE deleted_at IS NULL AND json_extract(payload_json, '$.limitRecovery.autoResume') = 1`;
    const resets = times(`SELECT json_extract(payload_json, '$.limitRecovery.resetAt') AS t ${recovering}`).filter((t) => Number.isFinite(t) && t > Date.now());
    rateLimitedUntil = resets.length ? Math.min(...resets) : null;
    const due = [
      // Parsed here, not compared as text: T3 notes expanded years sort first.
      ...times(`SELECT next_run_at AS t FROM scheduled_tasks
        WHERE enabled = 1 AND next_run_at IS NOT NULL AND last_run_status <> 'running'`),
      ...times(`SELECT MIN(due_at) AS t FROM scheduled_task_webhook_pending WHERE state = 'pending'`),
      ...resets,
      ...times(`SELECT json_extract(payload_json, '$.snoozedUntil') AS t ${recovering}`),
      Number(readFileSafe(TEST_DUE_PATH).trim() || NaN),
    ].filter((t) => Number.isFinite(t) && Date.now() - t < OVERDUE_MS);
    nextDueAt = due.length > 0 ? Math.min(...due) : null;

    if (eventCursor === null) {
      eventCursor = db.prepare("SELECT MAX(sequence) AS s FROM orchestration_events").get()?.s ?? 0;
      return false;
    }
    const events = db
      .prepare(
        `SELECT MAX(sequence) AS last, SUM(event_type IN (${PERSON_EVENTS.map(() => "?").join(",")})) AS person
         FROM orchestration_events WHERE sequence > ?`,
      )
      .get(...PERSON_EVENTS, eventCursor);
    eventCursor = events?.last ?? eventCursor;
    return (events?.person ?? 0) > 0;
  } finally {
    db.close();
  }
}

const LIVE_STATUSES = new Set(["queued", "preparing", "starting", "running", "waiting"]);
/** Request kinds T3 settles itself: nobody is waited on. */
const SELF_SETTLED = ["auth_refresh", "dynamic_tool_call"];

/**
 * The run stopped at a prompt only a person answers: an approval, or a question it can't go on
 * past. T3 marks the other questions `blocking: false`: the run works past them, or (left after a
 * restart) T3 takes the answer as a message. It does not hold the machine: nobody should pay while
 * it waits. A question survives the sleep; an approval survives a warm resume, after a cold one T3
 * expires it and the user sends a message to go on.
 */
function waitsOnPerson(thread) {
  const request = thread.pendingRuntimeRequest;
  if (request == null || request.blocking === false) return false;
  if (SELF_SETTLED.includes(request.kind)) return false;
  // A secret or a link card. The shell can't tell them apart, and a link card's agent works on.
  if (request.userOnly) return false;
  // A delegated child's question goes to the agent that delegated it, here or on another machine.
  const delegated = thread.lineage?.relationshipToParent === "subagent" || thread.delegatedFrom != null;
  return !(delegated && request.kind === "user_input");
}

/**
 * The threads among `waiting` whose run works on beside the prompt: anything T3 counts as
 * background work, less the tools a pending prompt holds up. That is a command, a tool or a
 * subagent still running in any run but a rolled-back one, less a persistent tool (it never
 * ends), and the tasks in the provider thread's roster (Claude's background commands). T3 lists
 * none of it while a run is active, so this reads its database. A prompt holds up the tool its
 * approval hangs under (Claude, Codex) or, in ACP, the one in its provider turn it shares a
 * native id with. OpenCode and Pi tie theirs to no tool, so it works on. A subagent always
 * counts: the prompt may be its own, while its parent works on. T3 shows a thread's prompt from
 * any run, and Pi asks outside one: a prompt not in the active run stops nothing, so that run
 * works on. Unreadable: all of them work, so none is cut off.
 */
function workingBesidePrompt(waiting, ownWork) {
  if (waiting.size === 0) return new Set();
  try {
    const db = new DatabaseSync(DB_PATH, { readOnly: true });
    try {
      const rows = db
        .prepare(
          `WITH waiting(thread_id, provider_thread_id, run_id, request_id) AS (
             SELECT json_extract(value, '$.id'), json_extract(value, '$.activeProviderThreadId'),
               json_extract(value, '$.activeRunId'), json_extract(value, '$.requestId')
             FROM json_each(?)
           )
           SELECT waiting.thread_id AS threadId, item.type AS kind,
             json_extract(item.payload_json, '$.childThreadId') AS childThreadId
           FROM waiting
           JOIN orchestration_v2_projection_turn_items AS item ON item.thread_id = waiting.thread_id
           LEFT JOIN orchestration_v2_projection_runs AS run ON run.run_id = item.run_id
           WHERE item.type IN ('command_execution', 'dynamic_tool', 'subagent')
             AND item.status IN ('pending', 'running', 'waiting')
             AND run.status IS NOT 'rolled_back'
             AND json_extract(item.payload_json, '$.input.persistent') IS NOT 1
             AND (item.type = 'subagent' OR NOT EXISTS (
               SELECT 1 FROM orchestration_v2_projection_runtime_requests AS request
               JOIN orchestration_v2_projection_nodes AS gate ON gate.node_id = request.node_id
               WHERE request.thread_id = waiting.thread_id AND request.status = 'pending'
                 AND request.kind NOT IN (${SELF_SETTLED.map((k) => `'${k}'`).join(", ")})
                 AND (gate.parent_node_id = item.node_id
                   OR request.provider_turn_id = item.provider_turn_id
                     AND json_extract(request.payload_json, '$.nativeRequestRef.nativeId')
                       = json_extract(item.payload_json, '$.nativeItemRef.nativeId'))
             ))
           UNION ALL
           SELECT waiting.thread_id, json_extract(task.value, '$.kind'),
             json_extract(task.value, '$.childThreadId')
           FROM waiting
           JOIN orchestration_v2_projection_provider_threads AS roster
             ON roster.thread_id = waiting.thread_id
             AND roster.provider_thread_id = COALESCE(waiting.provider_thread_id, roster.provider_thread_id)
           JOIN json_each(roster.payload_json, '$.pendingBackgroundTasks') AS task
           UNION ALL
           SELECT waiting.thread_id, 'run', NULL
           FROM waiting
           LEFT JOIN orchestration_v2_projection_runtime_requests AS request
             ON request.runtime_request_id = waiting.request_id
           LEFT JOIN orchestration_v2_projection_nodes AS gate ON gate.node_id = request.node_id
           WHERE gate.run_id IS NOT waiting.run_id`,
        )
        .all(
          JSON.stringify(
            Array.from(waiting, (t) => ({
              id: t.id,
              activeProviderThreadId: t.activeProviderThreadId,
              activeRunId: t.activeRunId,
              requestId: t.pendingRuntimeRequest.id,
            })),
          ),
        );
      return new Set(rows.filter(ownWork).map((r) => r.threadId));
    } finally {
      db.close();
    }
  } catch (e) {
    log("background work unavailable", e.message);
    return new Set(Array.from(waiting, (t) => t.id));
  }
}

/**
 * Agent runs in flight and background work, but not runs waiting on a person with nothing else
 * running: those count apart.
 */
async function checkWorking() {
  const res = await fetch(`${T3_ORIGIN}/api/orchestration/shell`, {
    headers: { authorization: `Bearer ${config.t3Token}`, "x-t3-orchestration-protocol": "2" },
    signal: AbortSignal.timeout(10_000),
  });
  if (!res.ok) throw new Error(`shell snapshot: HTTP ${res.status}`);
  const threads = (await res.json()).threads ?? [];
  // A subagent T3 runs as its own thread on this machine counts by its own state: waiting for it
  // holds nothing more, so a child waiting on a person doesn't keep its parent's machine up. A
  // provider's own background agent shows no runs of its own, and one elsewhere isn't seen here:
  // both hold it through the parent.
  const here = new Set(threads.filter((t) => t.creationSource !== "provider").map((t) => t.id));
  const ownWork = (task) => !(task.kind === "subagent" && here.has(task.childThreadId));
  // T3 lists a watched pull request as a task, awaited only while its checks run: after that a
  // person moves it next, so it holds nothing. T3 adds these to the shell's list alone, never to
  // the provider roster read beside a prompt.
  const holds = (task) => ownWork(task) && !(task.taskId.startsWith("pull-request-watch:") && task.awaited !== true);
  // A pending request alone is no run: one left after a restart has none.
  const running = (t) => t.activeRunId != null || t.activityRunStatus != null || LIVE_STATUSES.has(t.status);
  const waiting = new Set(threads.filter((t) => running(t) && waitsOnPerson(t)));
  const besidePrompt = workingBesidePrompt(waiting, ownWork);
  const live = threads.filter(
    (t) =>
      (t.pendingBackgroundTasks ?? []).some(holds) ||
      (running(t) && (!waiting.has(t) || besidePrompt.has(t.id))),
  );
  const subagents = live.filter((t) => t.lineage?.relationshipToParent === "subagent").length;
  return { threads: live.length - subagents, subagents, waiting: waiting.size };
}

/** The orchestration high-water marks T3 itself compares resume cursors against. */
function readManifest() {
  const db = new DatabaseSync(DB_PATH, { readOnly: true });
  try {
    const global = db
      .prepare(
        `SELECT MAX(sequence) AS s FROM orchestration_events
         WHERE aggregate_kind = 'project' OR (application_event_version = 2 AND aggregate_kind = 'thread')`,
      )
      .get();
    const rows = db
      .prepare(
        `SELECT stream_id AS id, MAX(sequence) AS s FROM orchestration_events
         WHERE application_event_version = 2 AND aggregate_kind = 'thread' GROUP BY stream_id`,
      )
      .all();
    return {
      sequence: global?.s ?? 0,
      threads: Object.fromEntries(rows.map((r) => [r.id, r.s])),
    };
  } finally {
    db.close();
  }
}


/** Publishes the manifest. Only right after a fresh check found no agent working. */
function drain() {
  try {
    manifest = readManifest();
  } catch (e) {
    log("manifest unavailable", e.message);
    manifest = null;
  }
  phase = "draining";
  drainStartedAt = Date.now();
  log("draining", manifest?.sequence);
}

/** Anything happened since the manifest: someone uses the machine after all. */
function newEvents() {
  let current = null;
  try {
    current = readManifest();
  } catch {}
  return manifest !== null && current !== null && current.sequence !== manifest.sequence;
}

/** Stops the pings: the VM sleeps unless something calls it off first. */
function finishDrain() {
  if (newEvents()) return touch("new events");
  phase = "drained";
  drainedAt = Date.now();
  log("drained: keepalive pings stopped");
}

/** Someone uses the machine: it stays up, and CPU load may hold it up again. */
function touch(reason) {
  lastUsedAt = Date.now();
  hold(reason);
}

/** Keeps the machine up and restarts the idle countdown, calling off a sleep in progress. */
function hold(reason) {
  sleepRequested = false;
  lastActivityAt = Date.now();
  const wasDrained = phase === "drained";
  if (phase !== "active") log(`back to active: ${reason}`);
  phase = "active";
  manifest = null;
  acked = false;
  drainedAt = null;
  // At once: Agent37 may be about to sleep it.
  if (wasDrained) ping();
}

/**
 * Whatever holds the machine up, after a fresh refreshWorking(): true if anything does. A person's
 * event counts once, so only one caller may look at a time (ticks and /sleep-check are serial).
 */
function held() {
  let personActed = false;
  try {
    personActed = readT3State();
  } catch (e) {
    log("T3 state unavailable", e.message);
  }
  if (agentsWorking()) return touch("agent working"), true;
  if (personActed) return touch("used in T3"), true;
  if (keptAwake()) return touch("kept awake"), true;
  if (cpuBusy()) return hold("cpu busy"), true;
  if (dueSoon()) return hold("work due"), true;
  // Can't tell: don't sleep, but it isn't activity either, so flaky checks can't hold it up
  // forever (unknownBusy ends after UNKNOWN_BUSY_MS).
  if (unknownBusy()) {
    if (phase !== "active") hold("T3 not answering");
    return true;
  }
  return false;
}

/**
 * A long gap between ticks: the VM slept and woke. A sleep ends a keep-awake. Drained, it stays
 * drained: whoever woke it says why (the app with /activity, a cron with the work now due, which
 * holds it up); a stray request lets it sleep again after idleTimeoutSecs.
 */
function onResumed(gapMs) {
  resumedAt = Date.now();
  log(`resumed after ${Math.round(gapMs / 1000)}s`);
  if (keepAwakeUntil !== 0) setKeepAwake(0);
  if (phase === "active") touch("resumed");
}

// --- keepalive ----------------------------------------------------------------------------

const keepalive = { lastPingAt: null, lastOkAt: null, failures: 0, lastError: null };
let pinging = false;

/** One request to the VM's own public URL: edge traffic, which Agent37 counts as use. */
async function ping() {
  if (config.portable || pinging) return;
  pinging = true;
  keepalive.lastPingAt = Date.now();
  try {
    const res = await fetch(`${config.keepaliveUrl.replace(/\/+$/, "")}/keepalive`, {
      signal: AbortSignal.timeout(20_000),
    });
    await res.arrayBuffer();
    if (res.status !== 204) throw new Error(`HTTP ${res.status}`);
    keepalive.lastOkAt = Date.now();
    keepalive.failures = 0;
    keepalive.lastError = null;
  } catch (e) {
    keepalive.failures++;
    keepalive.lastError = e.message;
    log("keepalive ping failed", e.message);
  } finally {
    pinging = false;
  }
}

function pingIfDue() {
  if (config.portable) return;
  if (phase !== "drained" && Date.now() - (keepalive.lastPingAt ?? 0) >= PING_EVERY_MS) ping();
}

// --- wake cron ----------------------------------------------------------------------------

/** The cron this watchdog made: { id, at (ms, the minute it fires), schedule }, or null. */
let cron = parseJson(readFileSafe(CRON_PATH));
/** none | scheduled | unsupported (Agent37 refused: 400) | failed (anything else; retried). */
const wakeCron = { state: cron ? "scheduled" : "none", error: null, since: 0 };
let cronSync = null;

function parseJson(s) {
  try {
    return JSON.parse(s);
  } catch {
    return null;
  }
}

function managedToken() {
  const fromFile = readFileSafe(AGENT37_ENV_PATH)
    .split("\n")
    .find((l) => l.startsWith("AGENT37_MANAGED_TOKEN="));
  return (process.env.AGENT37_MANAGED_TOKEN || fromFile?.slice("AGENT37_MANAGED_TOKEN=".length) || "").trim();
}

/** Agent37's in-VM API, with the VM's own token. */
async function starter(method, path, body) {
  const token = managedToken();
  if (!token) throw new Error("no AGENT37_MANAGED_TOKEN");
  const res = await fetch(`${STARTER_ORIGIN}${path}`, {
    method,
    headers: { authorization: `Bearer ${token}`, ...(body ? { "content-type": "application/json" } : {}) },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(15_000),
  });
  const json = parseJson(await res.text());
  return { status: res.status, json, message: json?.error?.message ?? json?.message ?? `HTTP ${res.status}` };
}

/** Cron fields for the UTC minute of `ms`: "M H D Mon *". Fires again a year later: deleted before. */
function cronSchedule(ms) {
  const d = new Date(ms);
  return `${d.getUTCMinutes()} ${d.getUTCHours()} ${d.getUTCDate()} ${d.getUTCMonth() + 1} *`;
}

/** The minute the cron should fire, or null for none: going to sleep with work due later. */
function wantedCron() {
  if (config.budgetHold || phase === "active" || nextDueAt === null) return null;
  const at = Math.floor((nextDueAt - CRON_LEAD_MS) / 60_000) * 60_000;
  // Due sooner, it holds the machine up instead (dueSoon).
  return at > Date.now() + 60_000 ? at : null;
}

/** Makes the cron match wantedCron(): one at a time. */
function syncCron() {
  if (config.portable) return;
  cronSync ??= reconcileCron()
    .catch((e) => {
      wakeCron.state = "failed";
      wakeCron.error = e.message;
      wakeCron.since = Date.now();
      log("wake cron", e.message);
    })
    .finally(() => (cronSync = null));
  return cronSync;
}

async function reconcileCron() {
  const want = wantedCron();
  // Fired already (its minute passed), no longer wanted, or for another time.
  if (cron && (cron.at !== want || cron.at < Date.now() - 60_000)) await deleteCron(cron.id);
  if (cron || want === null) return;
  const retryAfter = wakeCron.state === "unsupported" ? CRON_UNSUPPORTED_RETRY_MS : wakeCron.state === "failed" ? CRON_RETRY_MS : 0;
  if (Date.now() - wakeCron.since < retryAfter) return;
  const schedule = cronSchedule(want);
  const res = await starter("POST", "/api/starter/crons", { schedule, prompt: "a3dock wake", name: "a3dock-wake" });
  wakeCron.since = Date.now();
  if (res.status === 200 || res.status === 201) {
    cron = { id: res.json.id, at: want, schedule };
    writeFileSync(CRON_PATH, JSON.stringify(cron));
    wakeCron.state = "scheduled";
    wakeCron.error = null;
    log(`wake cron ${cron.id} at ${new Date(want).toISOString()} (${schedule})`);
  } else {
    // 400: this VM takes no crons (made from agent37-ubuntu itself). The app wakes it instead.
    wakeCron.state = res.status === 400 ? "unsupported" : "failed";
    wakeCron.error = res.message;
    log(`wake cron refused: ${res.status} ${res.message}`);
  }
}

async function deleteCron(id) {
  const res = await starter("DELETE", `/api/starter/crons/${encodeURIComponent(id)}`);
  if (res.status !== 200 && res.status !== 404) throw new Error(`deleting cron ${id}: ${res.status} ${res.message}`);
  if (cron?.id === id) {
    cron = null;
    rmSync(CRON_PATH, { force: true });
    if (wakeCron.state === "scheduled") wakeCron.state = "none";
  }
  log(`wake cron ${id} deleted`);
}

/** At start: any A3Dock wake cron left by an earlier watchdog (one killed mid-way) goes. */
async function deleteLeftoverCrons() {
  try {
    const res = await starter("GET", "/api/starter/crons");
    if (res.status !== 200) return;
    for (const c of res.json?.data ?? []) if (c.name === "a3dock-wake") await deleteCron(c.id);
  } catch (e) {
    log("listing crons", e.message);
  }
}

// --- loop and API -------------------------------------------------------------------------

// A distant rate limit can be hours away. Preserve the busy and hold checks below.
function idleTarget(now) {
  return config.sleepOnLimit !== false && rateLimitedUntil > now + CRON_LEAD_MS
    ? Math.min(30, config.sleepAfterSecs) : config.sleepAfterSecs;
}

async function tick() {
  const now = Date.now();
  // A drain begun during this tick's checks (by "Sleep now") waits for the next tick's.
  const drainBefore = drainStartedAt;
  if (now - lastTickAt > RESUMED_GAP_MS) onResumed(now - lastTickAt);
  lastTickAt = now;
  // While the machine must stay up, the ping comes first: nothing below may delay it.
  pingIfDue();
  sampleCpu();
  await refreshWorking();
  if (!held() && config.canSleep !== false) {
    const idleMs = now - lastActivityAt;
    if (phase === "active" && (config.budgetHold || idleMs >= idleTarget(now) * 1000)) drain();
    else if (phase === "draining" && drainStartedAt === drainBefore && (acked || now - drainStartedAt >= DRAIN_GRACE_MS)) {
      // The cron goes in before the pings stop: the app may sleep the VM as soon as it reads "drained".
      await syncCron();
      finishDrain();
    } else if (phase === "drained" && newEvents()) touch("new events");
  }
  await syncCron();
  pingIfDue();
}

// The billed disk (the home folder): the app grows it while the machine is idle once it is over
// 80% full. Null if it can't be read.
function disk() {
  try {
    const s = statfsSync(HOME);
    return { usedBytes: (s.blocks - s.bfree) * s.bsize, availBytes: s.bavail * s.bsize, sizeBytes: s.blocks * s.bsize };
  } catch {
    return null;
  }
}

// SSH sessions open on the VM (a shell from A3Dock's "Open terminal", scp, a port forward): sshd
// names each session's process `sshd: user@tty` (`sshd-session: ...` from OpenSSH 9.8). A person
// may be in one, so A3Dock doesn't grow the disk (a cold boot) under it. Null if /proc can't be read.
function sshSessions() {
  try {
    let n = 0;
    for (const pid of readdirSync("/proc")) {
      if (/^\d+$/.test(pid) && /^sshd(-session)?: \S+@/.test(readFileSafe(`/proc/${pid}/cmdline`).split("\0")[0])) n++;
    }
    return n;
  } catch {
    return null;
  }
}

function status() {
  return {
    phase,
    busy: isBusy(),
    cpuBusy: !agentsBusy() && cpuBusy(),
    agentsUnknown: unknownBusy(),
    workingThreads: working.threads,
    workingSubagents: working.subagents,
    // Not busy, but a T3 restart would expire what they wait on.
    waitingThreads: working.waiting,
    keepAwakeForever: keepAwakeUntil === Infinity,
    keepAwakeSecs: Number.isFinite(keepAwakeUntil) ? Math.max(0, Math.ceil((keepAwakeUntil - Date.now()) / 1000)) : 0,
    idleSecs: Math.floor((Date.now() - lastActivityAt) / 1000),
    sleepAfterSecs: config.sleepAfterSecs,
    idleTargetSecs: idleTarget(Date.now()),
    sleepOnLimit: config.sleepOnLimit !== false,
    budgetHold: Boolean(config.budgetHold),
    rateLimitedUntil,
    idleTimeoutSecs: config.idleTimeoutSecs,
    nextDueAt,
    workDue: dueSoon(),
    // While draining or drained, the sequence the machine sleeps at: the proxy trusts its capture
    // only when they match.
    manifest: phase === "active" ? null : manifest,
    drainedAt,
    resumedAt,
    keepalive,
    wakeCron: { state: wakeCron.state, at: cron?.at ?? null, error: wakeCron.error },
    disk: disk(),
    sshSessions: sshSessions(),
  };
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    let body = "";
    req.setEncoding("utf8");
    req.on("data", (c) => {
      body += c;
      if (body.length > 64_000) req.destroy();
    });
    req.on("end", () => resolve(body));
    req.on("error", reject);
  });
}

function authorized(req) {
  const given = Buffer.from(req.headers.authorization ?? "");
  const expected = Buffer.from(`Bearer ${config.secret}`);
  return given.length === expected.length && timingSafeEqual(given, expected);
}

// Committed Git objects travel in the request body, never in a provider's
// command history. The caller cannot pick an arbitrary guest path. Only the
// next chunk of an upload started by this watchdog can append to its file.
const bundles = new Map();
const chunkSize = 1024 * 1024;
const bundleLifetime = 10 * 60_000;
function removeBundle(path) {
  try { rmSync(path, { force: true }); } catch { /* Retry on the next boot. */ }
}
// A disk restore can leave the file behind without the process that owned its
// expiry timer. Leave time for an in-flight checkout to finish after a restart.
for (const name of readdirSync(DIR)) {
  if (!/^handoff-[A-Za-z0-9_-]{43}\.bundle$/.test(name)) continue;
  const path = join(DIR, name);
  try {
    const remaining = Math.min(bundleLifetime, statSync(path).mtimeMs + bundleLifetime - Date.now());
    if (remaining <= 0) removeBundle(path);
    else setTimeout(removeBundle, remaining, path).unref();
  } catch { /* The checkout may already have removed it. */ }
}
async function handoff(req, reply) {
  const match = /^\/handoff\/([A-Za-z0-9_-]{43})\/(\d+)\/(\d+)$/.exec(req.url);
  if (!match) return reply(400);
  const [, id, start, length] = match;
  const offset = Number(start), total = Number(length);
  const size = Math.min(chunkSize, total - offset);
  if (!Number.isSafeInteger(total) || !Number.isSafeInteger(offset) ||
      total > 32 * chunkSize || size < 1 || offset % chunkSize !== 0) return reply(400);
  const path = join(DIR, "handoff-" + id + ".bundle");
  let transfer = bundles.get(id);
  if (offset === 0 && !transfer) {
    transfer = { offset, total, writing: false };
    bundles.set(id, transfer);
  }
  if (!transfer || transfer.writing || transfer.offset !== offset || transfer.total !== total) return reply(409);
  transfer.writing = true;
  const cleanup = () => {
    bundles.delete(id);
    clearTimeout(transfer.timer);
    if (transfer.owned) removeBundle(path);
  };
  try {
    const data = Buffer.allocUnsafe(size);
    let received = 0;
    for await (const chunk of req) {
      if (received + chunk.length > size) throw new Error("Chunk too large");
      chunk.copy(data, received);
      received += chunk.length;
    }
    if (received !== size) throw new Error("Incomplete chunk");
    const file = await open(path, offset === 0 ? "wx" : "r+", 0o600);
    transfer.owned = true;
    try {
      if ((await file.stat()).size !== offset) throw new Error("Unexpected offset");
      let written = 0;
      while (written < size) {
        const { bytesWritten } = await file.write(data, written, size - written, offset + written);
        if (!bytesWritten) throw new Error("Incomplete write");
        written += bytesWritten;
      }
    } finally {
      await file.close();
    }
    transfer.offset += size;
    transfer.writing = false;
    // Checkout unlinks immediately. Bound the lifetime of interrupted transfers.
    clearTimeout(transfer.timer);
    transfer.timer = setTimeout(cleanup, bundleLifetime).unref();
    return reply(204);
  } catch {
    cleanup();
    return reply(400);
  }
}

const server = createServer(async (req, res) => {
  const reply = (code, value) => {
    res.writeHead(code, { "content-type": "application/json" });
    res.end(value === undefined ? "" : JSON.stringify(value));
  };
  if (!authorized(req)) return reply(401, { error: "unauthorized" });
  try {
    if (req.method === "POST" && req.url.startsWith("/handoff/")) return await handoff(req, reply);
    if (req.method === "GET" && req.url === "/status") return reply(200, status());
    if (req.method === "GET" && req.url === "/status?fresh") {
      // The delete guard: agents as of now, not as of the last tick.
      await refreshWorking();
      return reply(200, status());
    }
    // The desktop stages this one-use installer only for an opted-in, new
    // machine. Claim it atomically. Error text, the body and CLI output are private.
    if (req.method === "POST" && req.url === "/developer") {
      const installer = join(DIR, "developer.once.mjs");
      try {
        renameSync(join(DIR, "developer.mjs"), installer);
      } catch {
        return reply(404);
      }
      try {
        const body = await readBody(req);
        const ok = await new Promise((resolve) => {
          const child = spawn(process.execPath, [installer], { stdio: ["pipe", "ignore", "ignore"], timeout: 100000 });
          child.on("error", () => resolve(false));
          child.on("exit", (code) => resolve(code === 0));
          child.stdin.on("error", () => resolve(false));
          child.stdin.end(body);
        });
        return reply(ok ? 204 : 422);
      } catch {
        return reply(400);
      } finally {
        rmSync(installer, { force: true });
      }
    }
    if (req.method === "POST" && req.url === "/policy") {
      const { sleepAfterSecs, sleepOnLimit, budgetHold } = JSON.parse(await readBody(req));
      if (!Number.isInteger(sleepAfterSecs) || sleepAfterSecs < 60 || sleepAfterSecs > 86400 ||
          typeof sleepOnLimit !== "boolean" || typeof budgetHold !== "boolean") {
        return reply(400, { error: "Invalid idle policy" });
      }
      const updated = { ...config, sleepAfterSecs, sleepOnLimit, budgetHold };
      writeFileSync(CONFIG_PATH + ".policy", JSON.stringify(updated), { mode: 0o600 });
      renameSync(CONFIG_PATH + ".policy", CONFIG_PATH);
      Object.assign(config, updated);
      return reply(200, status());
    }
    if (req.method === "POST" && req.url === "/activity") {
      // { resumed }: the app just woke the VM from a sleep. A tick only notices a freeze of
      // RESUMED_GAP_MS or more.
      const { resumed } = JSON.parse((await readBody(req)) || "{}");
      if (resumed) {
        resumedAt = Date.now();
        setKeepAwake(0);
      }
      touch(resumed ? "woken by the app" : "user activity");
      pingIfDue();
      return reply(200, status());
    }
    if (req.method === "POST" && req.url === "/drain") {
      if (config.canSleep === false) return reply(409, { error: "This provider cannot sleep" });
      // "Sleep now" from the tray. Never mid-turn; it does end a keep-awake. Drains on this fresh
      // check; the tick decides the rest as usual.
      await refreshWorking();
      // A busy CPU alone doesn't refuse: "Sleep now" is the user's explicit call.
      if (agentsBusy()) {
        const error = agentsWorking() ? "an agent is working" : "could not check agents";
        return reply(409, { error, ...status() });
      }
      setKeepAwake(0);
      if (phase === "active") drain();
      sleepRequested = true;
      return reply(200, status());
    }
    if (req.method === "POST" && req.url === "/keep-awake") {
      // { minutes }: null = until stopped, 0 ends it. Counted on this machine's clock, never the laptop's.
      const { minutes } = JSON.parse((await readBody(req)) || "{}");
      const valid = minutes === null || (Number.isInteger(minutes) && minutes >= 0 && minutes <= MAX_KEEP_AWAKE_MINUTES);
      if (!valid) return reply(400, { error: "minutes must be null (until stopped) or 0 to " + MAX_KEEP_AWAKE_MINUTES });
      setKeepAwake(minutes);
      if (minutes !== 0) touch("keep awake");
      pingIfDue();
      return reply(200, status());
    }
    if (req.method === "POST" && req.url === "/sleep-ack") {
      // The proxy captured this state: no need to wait out the grace period. The next tick
      // decides, after its usual checks.
      const { sequence } = JSON.parse((await readBody(req)) || "{}");
      if (phase === "draining" && manifest && sequence === manifest.sequence) acked = true;
      return reply(200, status());
    }
    if (req.method === "POST" && req.url === "/sleep-check") {
      // The app is about to sleep the VM with Agent37's API: only if, checked now, it is still
      // drained and nothing holds it up. 200 says go. Checked with the tick's own checks, and
      // never beside a tick, so a person's event is seen by one of them.
      const go = await serially(async () => {
        if (phase !== "drained") return false;
        await refreshWorking();
        if (held() || newEvents()) {
          if (phase === "drained") touch("new events");
          return false;
        }
        await syncCron();
        return phase === "drained";
      });
      return go ? reply(200, status()) : reply(409, { error: "not drained", ...status() });
    }
    reply(404, { error: "not found" });
  } catch (e) {
    reply(400, { error: e.message });
  }
});

// Only GET /keepalive, with no credentials: this port has an unauthenticated public URL.
const keepaliveServer = createServer((req, res) => {
  res.writeHead(req.method === "GET" && req.url === "/keepalive" ? 204 : 404);
  res.end();
});

let running = Promise.resolve();
/** Runs `f` after the tick or check before it: one at a time. */
function serially(f) {
  const result = running.then(f);
  running = result.catch(() => {});
  return result;
}

// One tick at a time: a slow T3 check must never finish after a newer tick decided otherwise.
async function loop() {
  await serially(tick).catch((e) => log("tick failed", e.message));
  setTimeout(loop, TICK_MS);
}

server.listen(PORT, config.portable ? "127.0.0.1" : "0.0.0.0", () => log(`watchdog on ${server.address().port}, sleep after ${config.sleepAfterSecs}s`));
if (!config.portable) {
  keepaliveServer.listen(KEEPALIVE_PORT, "0.0.0.0");
  deleteLeftoverCrons();
}
loop();
