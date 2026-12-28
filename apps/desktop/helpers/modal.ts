// Modal exposes gRPC through its official SDK. Only the Rust parent knows the keychain,
// and no secret is passed in argv, the process environment or a file.
import { ModalClient, NotFoundError, type Sandbox } from "modal";

interface Request {
  tokenId: string;
  tokenSecret: string;
  action: "list" | "get" | "create" | "exec" | "route" | "snapshot" | "deleteImage" | "delete";
  app: string;
  id: string;
  args: {
    command?: string;
    image?: string;
    name?: string;
    tags?: Record<string, string>;
    gpu?: string;
    cpu?: number;
    memoryMiB?: number;
  };
  port: number;
}

async function describe(sandbox: Sandbox) {
  const [status, tags] = await Promise.all([sandbox.status(), sandbox.getTags()]);
  return {
    id: sandbox.sandboxId,
    state: status.state,
    failed: status.terminatedWithError,
    tags,
  };
}

export async function dispatch(client: ModalClient, request: Request) {
  const { action, id, app, args, port } = request;
  if (action === "list") {
    const machines = [];
    for await (const sandbox of client.sandboxes.list({ tags: { app } })) {
      machines.push(await describe(sandbox));
    }
    return machines;
  }
  if (action === "create") {
    if (!args.image || !args.name) throw new Error("Missing launch settings");
    const owner = await client.apps.fromName(app, { createIfMissing: true });
    const image = args.image.startsWith("image:")
      ? await client.images.fromId(args.image.slice(6))
      : client.images.fromRegistry(args.image);
    const sandbox = await client.sandboxes.create(owner, image, {
      name: args.name,
      tags: args.tags,
      cpu: args.cpu,
      memoryMiB: args.memoryMiB,
      gpu: args.gpu || undefined,
      encryptedPorts: [port],
      timeoutMs: 24 * 60 * 60 * 1000,
    });
    // Persist the ID before any additional round trip.
    return { id: sandbox.sandboxId, state: "created", tags: args.tags };
  }
  if (action === "deleteImage") {
    if (!/^im-[a-zA-Z0-9_-]+$/.test(id)) throw new Error("Invalid checkpoint ID");
    try {
      await client.images.delete(id);
    } catch (error) {
      if (!(error instanceof NotFoundError)) throw error;
    }
    return null;
  }
  let sandbox: Sandbox;
  try {
    sandbox = await client.sandboxes.fromId(id);
  } catch (error) {
    if ((action === "get" || action === "delete") && error instanceof NotFoundError) return null;
    throw error;
  }
  switch (action) {
    case "get":
      return describe(sandbox);
    case "exec": {
      if (!args.command) throw new Error("Missing command");
      const process = await sandbox.exec(["bash", "-lc", args.command], { timeoutMs: 600000 });
      const [stdout, stderr, exitCode] = await Promise.all([
        process.stdout.readText(), process.stderr.readText(), process.wait(),
      ]);
      return { stdout, stderr, exitCode };
    }
    case "snapshot":
      return { id: (await sandbox.snapshotFilesystem({ ttlMs: null })).imageId };
    case "route":
      return { url: (await sandbox.tunnels(60000))[port].url };
    case "delete":
      await sandbox.terminate();
      return null;
    default:
      throw new Error("Unknown request");
  }
}

if (import.meta.main) {
  let client: ModalClient | undefined;
  try {
    const request: Request = JSON.parse(await Bun.stdin.text());
    if (!request.tokenId || !request.tokenSecret) throw new Error("Missing credentials");
    client = new ModalClient({
      tokenId: request.tokenId, tokenSecret: request.tokenSecret, logLevel: "error",
    });
    const value = await dispatch(client, request);
    process.stdout.write(JSON.stringify(value));
  } catch {
    // SDK errors can include request metadata. Only return a failed exit status.
    process.exitCode = 1;
  } finally {
    client?.close();
  }
}
