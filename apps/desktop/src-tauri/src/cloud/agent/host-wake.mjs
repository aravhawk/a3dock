// Optional control-plane wake service. The guest watchdog always reports the
// next due time to the desktop, which covers hosts without a confirmed alarm.
import { rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

// Agent37 refused crons for this VM (made from agent37-ubuntu itself): asked again only this rarely.
const CRON_UNSUPPORTED_RETRY_MS = 6 * 60 * 60_000;
const CRON_RETRY_MS = 60_000;
export function wakeService(DIR, log, readFileSafe, { env = process.env, request = fetch } = {}) {
  const origin = (env.AGENT37_STARTER_API_ORIGIN || "https://www.agent37.com").replace(/\/+$/, "");
  // The wake cron this watchdog made, so a restarted one deletes it.
  const CRON_PATH = join(DIR, "cron.json");
  // boot.sh's copy of the AGENT37_* variables, for a watchdog started without them.
  const AGENT37_ENV_PATH = join(DIR, "agent37.env");
  /** The cron this watchdog made: { id, at (ms, the minute it fires), schedule }, or null. */
  let cron = parseJson(readFileSafe(CRON_PATH));
  /** none | scheduled | unsupported (Agent37 refused: 400) | failed (anything else; retried). */
  const wakeCron = { state: cron ? "scheduled" : "none", error: null, since: 0 };
  let cronSync = Promise.resolve();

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
    return (env.AGENT37_MANAGED_TOKEN || fromFile?.slice("AGENT37_MANAGED_TOKEN=".length) || "").trim();
  }

  /** Agent37's in-VM API, with the VM's own token. */
  async function starter(method, path, body) {
    const token = managedToken();
    if (!token) throw new Error("no AGENT37_MANAGED_TOKEN");
    const res = await request(`${origin}${path}`, {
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

  /** Makes the cron match wantedCron(): one at a time. */
  function sync(want) {
    // Queue changes that arrive during a control-plane call. A cancellation
    // must still remove a wakeup whose creation has not been acknowledged yet.
    cronSync = cronSync.then(() => reconcileCron(want))
      .catch((e) => {
        wakeCron.state = "failed";
        wakeCron.error = e.message;
        wakeCron.since = Date.now();
        log("wake cron", e.message);
      });
    return cronSync;
  }

  async function reconcileCron(want) {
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
  return {
    sync,
    cleanup: () => (cronSync = cronSync.then(deleteLeftoverCrons)),
    status: () => ({ state: wakeCron.state, at: cron?.at ?? null, error: wakeCron.error }),
  };
}
