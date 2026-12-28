import { test } from "node:test";
import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";

async function guest(t, canSleep = true, prepare) {
  const home = mkdtempSync(join(tmpdir(), "a3dock-watchdog-"));
  const dir = join(home, ".a3dock");
  const file = join(dir, "config.json");
  t.after(() => rmSync(home, { recursive: true, force: true }));
  mkdirSync(dir, { mode: 0o700 });
  mkdirSync(join(home, ".t3/userdata"), { recursive: true });
  const config = { secret: "test-only", t3Token: "fixture", sleepAfterSecs: 420, portable: true, canSleep };
  writeFileSync(file, JSON.stringify(config), { mode: 0o600 });
  const db = new DatabaseSync(join(home, ".t3/userdata/statev2.sqlite"));
  db.exec(`CREATE TABLE orchestration_events(sequence INTEGER, event_type TEXT, stream_id TEXT, aggregate_kind TEXT, application_event_version INTEGER);
           CREATE TABLE orchestration_v2_projection_threads(deleted_at TEXT, payload_json TEXT)`);
  const reset = new Date(Date.now() + 5 * 3600_000).toISOString();
  db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (NULL, ?)").run(JSON.stringify({
    limitRecovery: { autoResume: true, resetAt: reset },
  }));
  db.close();
  prepare?.(dir);
  const child = fork(new URL("../src-tauri/src/machine/watchdog.mjs", import.meta.url), [], {
    env: { HOME: home, A3DOCK_WATCHDOG_PORT: "0" }, silent: true,
    execArgv: ["--import", new URL("./watchdog-fixture.mjs", import.meta.url).href],
  });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      const done = once(child, "exit");
      child.kill();
      await done;
    }
  });
  let log = "";
  const started = new Promise((resolve, reject) => {
    child.stdout.on("data", (s) => {
      log += s;
      const port = log.match(/watchdog on (\d+)/)?.[1];
      if (port) resolve(port);
    });
    child.once("exit", () => reject(new Error("Watchdog did not start")));
  });
  const [port] = await Promise.all([started, once(child, "message")]);
  const request = (path, body, credential = config.secret) => fetch("http://127.0.0.1:" + port + path, {
    method: body ? "POST" : "GET", headers: { authorization: "Bearer " + credential },
    body: Buffer.isBuffer(body) ? body : JSON.stringify(body),
  });
  const status = async () => (await request("/status")).json();
  const tick = async (seconds, working = false) => {
    const done = once(child, "message");
    child.send({ advance: seconds * 1000, working });
    await done;
    return status();
  };
  return { request, status, tick, reset: Date.parse(reset), file, dir, log: () => log };
}

const policy = { sleepOnLimit: false, sleepAfterSecs: 600, budgetHold: false };
test("a disk restore expires abandoned handoffs without removing a recent checkout or unrelated files", { timeout: 10000 }, async t => {
  const expired = "handoff-" + "b".repeat(43) + ".bundle";
  const recent = "handoff-" + "c".repeat(43) + ".bundle";
  const other = "handoff-personal.bundle";
  const { dir } = await guest(t, true, root => {
    for (const name of [expired, recent, other]) {
      const path = join(root, name);
      writeFileSync(path, "fixture");
      if (name !== recent) utimesSync(path, 1, 1);
    }
  });
  assert.equal(existsSync(join(dir, expired)), false);
  assert.equal(readFileSync(join(dir, recent), "utf8"), "fixture");
  assert.equal(readFileSync(join(dir, other), "utf8"), "fixture");
});

test("branch transfer accepts ordered binary chunks only and removes partial writes", { timeout: 10000 }, async t => {
  const { request, dir } = await guest(t);
  const first = Buffer.alloc(1024 * 1024, 0xa5);
  const last = Buffer.from([0, 255, 1, 2, 3]);
  const size = first.length + last.length;
  const id = "a".repeat(43);
  const path = join(dir, "handoff-" + id + ".bundle");
  const route = (offset, total = size) => `/handoff/${id}/${offset}/${total}`;
  assert.equal((await request(route(0), last, "bad")).status, 401);
  assert.equal((await request("/handoff/a/0/5", last)).status, 400);
  assert.equal((await request(route(0, 32 * first.length + 1), last)).status, 400);
  assert.equal((await request(route(first.length), last)).status, 409);
  assert.equal(existsSync(path), false);
  assert.equal((await request(route(0), first)).status, 204);
  assert.equal(statSync(path).mode & 0o777, 0o600);
  assert.equal((await request(route(0), last)).status, 409);
  assert.equal((await request(route(first.length), last.subarray(1))).status, 400);
  assert.equal(existsSync(path), false);
  assert.equal((await request(route(0), first)).status, 204);
  assert.equal((await request(route(first.length), last)).status, 204);
  assert.deepEqual(readFileSync(path), Buffer.concat([first, last]));
  assert.equal((await request(route(first.length), last)).status, 409);
});

test("policy changes require authorization, validate the timer, persist privately and protect busy agents", { timeout: 10000 }, async t => {
  const { request, status, file, tick } = await guest(t);
  assert.equal((await request("/policy", policy, "another")).status, 401);
  for (const sleepAfterSecs of [0, 59, 86401, 60.1]) {
    assert.equal((await request("/policy", { ...policy, sleepAfterSecs })).status, 400);
  }
  assert.equal((await status()).sleepAfterSecs, 420);
  assert.equal((await request("/policy", policy)).status, 200);
  assert.equal(JSON.parse(readFileSync(file)).sleepAfterSecs, 600);
  assert.equal(statSync(file).mode & 0o777, 0o600);
  assert.equal((await tick(20)).idleTargetSecs, 600);
  assert.equal((await tick(20)).phase, "active");
  assert.equal((await request("/policy", { ...policy, budgetHold: true })).status, 200);
  assert.equal((await tick(5, true)).phase, "active");
  assert.equal((await request("/drain", {})).status, 409);
  assert.equal((await tick(5)).phase, "draining");
});

test("a distant usage reset shortens idle sleep while retaining a wake time and respecting active work", { timeout: 10000 }, async t => {
  const { request, tick, reset } = await guest(t);
  const active = await tick(20, true);
  assert.equal(active.phase, "active");
  assert.equal(active.idleTargetSecs, 30);
  assert.equal(active.rateLimitedUntil, reset);
  assert.equal((await tick(29)).phase, "active");
  const draining = await tick(1);
  assert.equal(draining.phase, "draining");
  assert.equal(draining.nextDueAt, reset);
  await request("/sleep-ack", { sequence: draining.manifest.sequence });
  assert.equal((await tick(5)).phase, "drained");
  const resume = await (await request("/activity", { resumed: true })).json();
  assert.equal(resume.phase, "active");
  assert.equal(resume.keepalive.lastPingAt, null);
});

test("non-pausing hosts stay active and accept a staged installer only once", { timeout: 10000 }, async t => {
  const { request, tick, dir, log } = await guest(t, false);
  await request("/policy", { ...policy, budgetHold: true });
  assert.equal((await tick(5)).phase, "active");
  assert.equal((await request("/drain", {})).status, 409);
  writeFileSync(join(dir, "developer.mjs"), 'import fs from "node:fs"; console.log(fs.readFileSync(0, "utf8"));');
  const payload = { value: "dummy-value-for-redaction" };
  assert.equal((await request("/developer", payload, "other")).status, 401);
  assert.equal((await request("/developer", payload)).status, 204);
  assert.equal((await request("/developer", payload)).status, 404);
  assert.ok(!existsSync(join(dir, "developer.once.mjs")));
  assert.doesNotMatch(log(), /dummy-value-for-redaction/);
});
