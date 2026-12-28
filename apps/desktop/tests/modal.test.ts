import { expect, test } from "bun:test";
import { type ModalClient, NotFoundError } from "modal";
import { dispatch } from "../helpers/modal";

test("Modal creates a tagged GPU sandbox, executes through the SDK and closes only on delete", async () => {
  let terminated = false;
  let settings: unknown;
  const sandbox = {
    sandboxId: "sb-test",
    getTags: async () => ({ app: "a3dock" }),
    status: async () => ({ state: "ready" }),
    exec: async (cmd: string[]) => {
      expect(cmd).toEqual(["bash", "-lc", "pwd"]);
      return { stdout: { readText: async () => "/root" }, stderr: { readText: async () => "" }, wait: async () => 0 };
    },
    tunnels: async () => ({ 3777: { url: "https://test.w.modal.host" } }),
    terminate: async () => { terminated = true; },
  };
  const client = {
    apps: { fromName: async (app: string) => app },
    images: { fromRegistry: (image: string) => image },
    sandboxes: {
      create: async (app: string, image: string, options: unknown) => {
        expect(app).toBe("a3dock");
        expect(image).toBe("node:24-bookworm");
        settings = options;
        return sandbox;
      },
      fromId: async (id: string) => { expect(id).toBe("sb-test"); return sandbox; },
      list: async function* () { yield sandbox; },
    },
  } as unknown as ModalClient;
  const request = {
    id: "sb-test", app: "a3dock", tokenId: "test", tokenSecret: "test", port: 3777,
    args: { name: "machine", image: "node:24-bookworm", gpu: "T4", command: "pwd", tags: { app: "a3dock" } },
  };
  expect(await dispatch(client, { ...request, action: "create" })).toMatchObject({ id: "sb-test", state: "created" });
  expect(settings).toMatchObject({ gpu: "T4", encryptedPorts: [3777], timeoutMs: 86400000 });
  expect(await dispatch(client, { ...request, action: "route" })).toEqual({ url: "https://test.w.modal.host" });
  expect(await dispatch(client, { ...request, action: "exec" })).toEqual({ stdout: "/root", stderr: "", exitCode: 0 });
  expect(await dispatch(client, { ...request, action: "list" })).toMatchObject([{ id: "sb-test", state: "ready" }]);
  expect(terminated).toBe(false);
  await dispatch(client, { ...request, action: "delete" });
  expect(terminated).toBe(true);
});

test("Modal propagates service failures instead of returning a missing machine", async () => {
  const client = { sandboxes: { fromId: async () => { throw new Error("permission denied"); } } } as unknown as ModalClient;
  await expect(dispatch(client, { action: "get", id: "sb-1", tokenId: "test", tokenSecret: "test", port: 3777, app: "a3dock", args: {} }))
    .rejects.toThrow("permission denied");
});

test("Modal captures a filesystem image and launches it through the image service", async () => {
  const image = { imageId: "im-test" };
  const sandbox = {
    sandboxId: "sb-test",
    snapshotFilesystem: async (options: unknown) => {
      expect(options).toEqual({ ttlMs: null });
      return image;
    },
  };
  const client = {
    apps: { fromName: async () => ({}) },
    images: { fromId: async (id: string) => { expect(id).toBe(image.imageId); return image; } },
    sandboxes: {
      fromId: async () => sandbox,
      create: async (_app: unknown, source: unknown) => { expect(source).toBe(image); return sandbox; },
    },
  } as unknown as ModalClient;
  const request = {
    id: "sb-test", app: "a3dock", tokenId: "test", tokenSecret: "test", port: 3777,
    args: { name: "machine", image: "image:im-test" },
  };
  expect(await dispatch(client, { ...request, action: "snapshot" })).toEqual({ id: "im-test" });
  expect(await dispatch(client, { ...request, action: "create" })).toMatchObject({ id: "sb-test" });
});

test("Modal releases only valid internal checkpoint IDs and retries safely", async () => {
  const released: string[] = [];
  const client = { images: { delete: async (id: string) => {
    released.push(id);
    if (id === "im-gone") throw new NotFoundError("gone");
    if (id === "im-unconfirmed") throw new Error("unconfirmed");
  } } } as unknown as ModalClient;
  const remove = (id: string) => dispatch(client, {
    action: "deleteImage", id, tokenId: "test", tokenSecret: "test", port: 3777, app: "a3dock", args: {},
  });
  expect(await remove("im-checkpoint")).toBeNull();
  expect(await remove("im-gone")).toBeNull();
  await expect(remove("im-unconfirmed")).rejects.toThrow("unconfirmed");
  await expect(remove("sb-other")).rejects.toThrow("Invalid checkpoint ID");
  await expect(remove("im-../other")).rejects.toThrow("Invalid checkpoint ID");
  expect(released).toEqual(["im-checkpoint", "im-gone", "im-unconfirmed"]);
});
