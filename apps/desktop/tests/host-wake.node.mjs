import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { wakeService } from "../src-tauri/src/cloud/agent/host-wake.mjs";

function alarm(t, replies) {
  const dir = mkdtempSync(join(tmpdir(), "a3dock-alarm-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const read = (file) => existsSync(file) ? readFileSync(file, "utf8") : "";
  const calls = [];
  const service = wakeService(dir, () => {}, read, {
    env: { AGENT37_MANAGED_TOKEN: "fixture" },
    request: async (url, { method, body }) => {
      calls.push([method, new URL(url).pathname, body && JSON.parse(body)]);
      const [status, data] = replies.shift();
      return Response.json(data, { status });
    },
  });
  return { calls, service, file: join(dir, "cron.json") };
}

test("a cancellation during alarm creation removes the confirmed job and local record", async (t) => {
  const { calls, service, file } = alarm(t, [
    [200, { data: [{ name: "others", id: "outside" }, { name: "a3dock-wake", id: "old" }] }],
    [404, {}], [201, { id: "new" }], [200, {}],
  ]);
  const at = Date.UTC(new Date().getUTCFullYear() + 1, 1, 15, 14, 30);
  await Promise.all([service.cleanup(), service.sync(at), service.sync(null)]);
  assert.deepEqual(calls.map(([method, path]) => [method, path]), [
    ["GET", "/api/starter/crons"], ["DELETE", "/api/starter/crons/old"],
    ["POST", "/api/starter/crons"], ["DELETE", "/api/starter/crons/new"],
  ]);
  assert.equal(calls[2][2].schedule, "30 14 15 2 *");
  assert.deepEqual(service.status(), { state: "none", at: null, error: null });
  assert.equal(existsSync(file), false);
});

test("a refused host alarm backs off and leaves wake scheduling to the desktop", async (t) => {
  const { calls, service } = alarm(t, [[400, { message: "not available" }]]);
  const at = Date.now() + 3600000;
  await service.sync(at);
  await service.sync(at);
  assert.deepEqual(service.status(), { state: "unsupported", at: null, error: "not available" });
  assert.equal(calls.length, 1);
});
