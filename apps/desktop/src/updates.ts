import type { Update } from "@tauri-apps/plugin-updater";

type Release = Pick<Update, "version" | "body" | "downloadAndInstall" | "close">;
export type UpdateState =
  | { phase: "idle" | "checking" | "current" | "unavailable" }
  | { phase: "available" | "installing" | "failed" | "relaunching" | "restart"; release: Release }
  | { phase: "downloading"; release: Release; percent?: number };

// The panel outlives Settings and individual accounts. Keep a single native handle
// until installation so navigation can't interrupt a download or start a second one.
export function createUpdater(find: () => Promise<Release | null>, restart: () => Promise<void>) {
  let state: UpdateState = { phase: "idle" };
  const listeners = new Set<() => void>();
  function set(next: UpdateState) {
    state = next;
    listeners.forEach((notify) => notify());
  }

  async function check(background = false) {
    if ("release" in state || state.phase === "checking" || (background && state.phase !== "idle")) return;
    set({ phase: "checking" });
    try {
      const release = await find();
      set(release ? { phase: "available", release } : { phase: "current" });
    } catch {
      // GitHub returns 404 until the first published release. Keep startup quiet.
      set({ phase: background ? "idle" : "unavailable" });
    }
  }

  async function install() {
    if (state.phase !== "available" && state.phase !== "failed" && state.phase !== "restart") return;
    const { release } = state;
    if (state.phase !== "restart") {
      set({ phase: "downloading", release });
      let total = 0;
      let bytes = 0;
      try {
        await release.downloadAndInstall((event) => {
          if (state.phase !== "downloading") return;
          if (event.event === "Started") total = event.data.contentLength ?? 0;
          if (event.event === "Finished") set({ phase: "installing", release });
          if (event.event === "Progress" && total) {
            bytes += event.data.chunkLength;
            const percent = Math.min(100, Math.floor(bytes * 100 / total));
            if (percent !== state.percent) set({ phase: "downloading", release, percent });
          }
        }, { timeout: 300_000 });
      } catch {
        set({ phase: "failed", release });
        return;
      }
    }
    if (state.phase !== "restart") await release.close().catch(() => {});
    set({ phase: "relaunching", release });
    try {
      await restart();
    } catch {
      set({ phase: "restart", release });
    }
  }

  return {
    check, install,
    snapshot: () => state,
    subscribe(notify: () => void) {
      listeners.add(notify);
      return () => listeners.delete(notify);
    },
  };
}

export const updates = createUpdater(
  async () => (await import("@tauri-apps/plugin-updater")).check({ timeout: 12_000 }),
  async () => (await import("@tauri-apps/plugin-process")).relaunch(),
);

export const supportsUpdates = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window
  && navigator.userAgent.includes("Macintosh");
