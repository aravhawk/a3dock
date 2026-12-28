import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { Update } from "@tauri-apps/plugin-updater";
import { UpdateCard } from "../src/components/Updates";
import { createUpdater, type UpdateState } from "../src/updates";
import { Header } from "../src/components/SubHeader";
import config from "../src-tauri/tauri.conf.json";

const render = (state: UpdateState) => renderToStaticMarkup(<UpdateCard state={state} />);
const done = async () => {};
const release = { version: "1.2.3", body: "Fix <script>\nSecond line", close: done, downloadAndInstall: done };

test("the panel and signed update feed use the A3Dock release identity", () => {
  expect(renderToStaticMarkup(<Header />)).toContain(">A3Dock<");
  expect(config.identifier).toBe("dev.aravjain.a3dock");
  expect(config.plugins.updater.requireSignedVersion).toBe(true);
  expect(config.plugins.updater.endpoints).toEqual([
    "https://github.com/aravhawk/a3dock/releases/latest/download/latest.json",
  ]);
});

test("offline and unpublished releases are quiet on startup and actionable on manual checks", async () => {
  for (const reason of ["offline", "Could not fetch a valid release JSON from the remote"]) {
    const updater = createUpdater(async () => { throw new Error(reason); }, done);
    await updater.check(true);
    expect(updater.snapshot().phase).toBe("idle");
    expect(render(updater.snapshot())).not.toContain("Couldn’t check");
    await updater.check();
    const html = render(updater.snapshot());
    expect(html).toContain("Couldn’t check");
    expect(html).toContain("Check for updates");
    expect(html).not.toContain("up to date");
  }
});

test("manual and scheduled checks share one request and distinguish no update", async () => {
  let calls = 0;
  const updater = createUpdater(async () => { calls++; return null; }, done);
  const checking = updater.check();
  expect(render(updater.snapshot())).toContain("Checking…");
  await Promise.all([checking, updater.check(true), updater.check()]);
  expect(calls).toBe(1);
  expect(render(updater.snapshot())).toContain("up to date");
});

test("an update shows escaped notes and progress, then installs and relaunches once", async () => {
  const phases: string[] = [];
  let downloads = 0;
  let restarts = 0;
  const downloadAndInstall: Update["downloadAndInstall"] = async (notify) => {
    downloads++;
    notify!({ event: "Started", data: { contentLength: 200 } });
    notify!({ event: "Progress", data: { chunkLength: 25 } });
    notify!({ event: "Progress", data: { chunkLength: 75 } });
    expect(render(updater.snapshot())).toContain("Downloading 50%");
    notify!({ event: "Finished" });
  };
  const updater = createUpdater(async () => ({ ...release, downloadAndInstall }), async () => { restarts++; });
  const unsubscribe = updater.subscribe(() => phases.push(updater.snapshot().phase));
  await updater.check(true);
  const html = render(updater.snapshot());
  expect(html).toContain("1.2.3");
  expect(html).toContain("Install &amp; Relaunch");
  expect(html).toContain("&lt;script&gt;");
  await Promise.all([updater.install(), updater.install(), updater.check()]);
  unsubscribe();
  expect(phases).toContain("installing");
  expect(updater.snapshot().phase).toBe("relaunching");
  expect([downloads, restarts]).toEqual([1, 1]);
});

test("unknown length stays indeterminate and retries never reinstall after a failed relaunch", async () => {
  let downloads = 0;
  let restarts = 0;
  const downloadAndInstall: Update["downloadAndInstall"] = async (notify) => {
    notify!({ event: "Started", data: {} });
    notify!({ event: "Progress", data: { chunkLength: 50 } });
    expect(render(updater.snapshot())).toContain("Downloading…");
    if (++downloads === 1) throw new Error("invalid signature");
  };
  const updater = createUpdater(async () => ({ ...release, downloadAndInstall }), async () => {
    if (++restarts === 1) throw new Error("restart failed");
  });
  await updater.check();
  await updater.install();
  expect(render(updater.snapshot())).toContain("Update failed");
  expect(restarts).toBe(0);
  await updater.install();
  expect(render(updater.snapshot())).toContain("Update installed");
  await updater.install();
  expect([downloads, restarts]).toEqual([2, 2]);
});
