// A single authenticated port for providers with session-specific ingress. T3, the
// watchdog and browser sign-in callbacks stay on loopback. Never forward a vendor key.
//
// It is also the machine's public ingress: a request with no gateway key reaches T3 only once
// the desktop has written this machine's public origin to public-access.json. T3 builds its
// OAuth URLs from Host and X-Forwarded-Proto, so both are set from that origin here, whatever
// the provider's edge sent.
import { timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer, request } from "node:http";
import { homedir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

/** Providers with a URL per port point it here, so their private gateway port stays private. */
export const PUBLIC_PORT = 3779;
const T3_PORT = 3773;

/** What outside MCP clients and the browser signing one in need. T3 authenticates each itself. */
const MCP_PATHS = new Set([
  "/mcp",
  "/.well-known/oauth-authorization-server",
  "/.well-known/oauth-protected-resource",
  "/.well-known/oauth-protected-resource/mcp",
  "/.well-known/t3/environment",
  "/oauth/mcp/authorize",
  "/oauth/mcp/register",
  "/oauth/mcp/approval",
  "/oauth/mcp/decision",
  "/oauth/mcp/token",
  "/oauth/mcp/revoke",
  // T3's consent page and what it loads.
  "/connect-agent",
  "/api/auth/session",
  "/favicon.ico",
  "/apple-touch-icon.png",
  "/manifest.webmanifest",
]);

const VENDOR_HEADER = /^(x-a3dock-|x-blaxel-|x-daytona-|x-forwarded-|x-vercel-|e2b-)/;

/** The public origin and reach the desktop asked for, if it did so for this very machine. */
function publicAccess(directory, instance) {
  try {
    const access = JSON.parse(readFileSync(join(directory, "public-access.json"), "utf8"));
    const origin = new URL(access.origin);
    // A disk copied to another machine must not carry the choice with it.
    if (origin.protocol !== "https:" || access.instance !== instance) return null;
    return { host: origin.host, full: access.full === true };
  } catch {
    return null;
  }
}

function mcpPath(path) {
  // No dot segments or escapes: T3 must route exactly the path checked here.
  if (/[%\\]|\/\/|\/\.\.?(\/|$)/.test(path)) return false;
  return MCP_PATHS.has(path) || path.startsWith("/assets/");
}

/** A request with no gateway key, as T3 should see it; or the status that refuses it. */
function publicTarget(req, directory, instance, t3Port = T3_PORT) {
  const access = publicAccess(directory, instance);
  if (!access) return 403;
  if (!req.url?.startsWith("/") || req.url.startsWith("//")) return 403;
  if (!access.full && !mcpPath(req.url.split("?")[0])) return 404;
  // The client's own authorization and cookie stay: T3 judges them.
  const headers = { ...req.headers, host: access.host };
  for (const name of Object.keys(headers)) {
    if (VENDOR_HEADER.test(name) || ["proxy-authorization", "forwarded", "x-agent37-key", "cf-ray"].includes(name)) {
      delete headers[name];
    }
  }
  headers["x-forwarded-proto"] = "https";
  // T3 treats an unforwarded loopback peer as on the private network. This one is the internet.
  headers["x-forwarded-for"] = "192.0.2.1";
  return { method: req.method, host: "127.0.0.1", port: t3Port, path: req.url, headers };
}

export function gateway(secret, template = false, directory = join(homedir(), ".a3dock"), options = {}) {
  const key = Buffer.from(secret);
  if (key.length < 32) throw new Error("Missing gateway key");

  function target(req) {
    // A template builder is never public.
    if (req.headers["x-a3dock-key"] === undefined && !template) {
      return publicTarget(req, directory, options.instance, options.t3Port);
    }
    if (options.publicOnly) return null;
    const given = Buffer.from(req.headers["x-a3dock-key"] ?? "");
    if (given.length !== key.length || !timingSafeEqual(given, key)) return null;
    const port = Number(req.headers["x-a3dock-port"]);
    if (template && port !== 3778 && port !== 3776) return null;
    if (!Number.isInteger(port) || port < 1024 || port > 65535 || [3775, 3777, 49983].includes(port)) return null;
    if (!req.url?.startsWith("/") || req.url.startsWith("//")) return null;
    const headers = { ...req.headers, host: "127.0.0.1:" + port };
    for (const name of Object.keys(headers)) {
      if (name.startsWith("x-a3dock-") || name.startsWith("x-blaxel-") || name.startsWith("x-daytona-")
          || name.startsWith("x-forwarded-") || name.startsWith("x-vercel-") || name.startsWith("e2b-")
          || ["authorization", "cookie", "proxy-authorization", "forwarded", "x-agent37-key"].includes(name)) {
        delete headers[name];
      }
    }
    if (req.headers["x-a3dock-authorization"]) headers.authorization = req.headers["x-a3dock-authorization"];
    if (req.headers["x-a3dock-cookie"]) headers.cookie = req.headers["x-a3dock-cookie"];
    if (port === 3778) {
      const session = req.headers["x-a3dock-terminal"];
      if (typeof session !== "string" || !/^[a-z0-9]{16}$/.test(session)) return null;
      const socketPath = join(directory, "terminal-" + session + ".sock");
      return { method: req.method, socketPath, path: req.url, headers };
    }
    return { method: req.method, host: "127.0.0.1", port, path: req.url, headers };
  }

  const server = createServer((req, res) => {
    const route = target(req);
    if (!route || typeof route === "number") return res.writeHead(route || 403).end();
    const upstream = request(route, (remote) => {
      res.writeHead(remote.statusCode, remote.headers);
      remote.on("error", () => res.destroy());
      remote.pipe(res);
    });
    upstream.on("error", () => {
      if (!res.headersSent) res.writeHead(502);
      res.end();
    });
    res.on("close", () => upstream.destroy());
    req.pipe(upstream);
  });
  server.on("upgrade", (req, client, head) => {
    const route = target(req);
    if (!route || typeof route === "number") return client.destroy();
    const upstream = request(route);
    client.on("error", () => upstream.destroy());
    upstream.on("error", () => client.destroy());
    upstream.on("response", (res) => { res.resume(); client.destroy(); });
    upstream.on("upgrade", (res, remote, first) => {
      client.write("HTTP/1.1 101 Switching Protocols\r\n");
      for (let i = 0; i < res.rawHeaders.length; i += 2) {
        client.write(res.rawHeaders[i] + ": " + res.rawHeaders[i + 1] + "\r\n");
      }
      client.write("\r\n");
      if (first.length) client.write(first);
      if (head.length) remote.write(head);
      remote.on("error", () => client.destroy());
      client.on("close", () => remote.destroy());
      remote.on("close", () => client.destroy());
      remote.pipe(client).pipe(remote);
    });
    upstream.end();
  });
  return server;
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  const template = process.argv[2] === "--template";
  const config = JSON.parse(readFileSync(join(homedir(), ".a3dock", template ? "template.json" : "config.json"), "utf8"));
  const host = config.loopbackOnly ? "127.0.0.1" : "0.0.0.0";
  const directory = join(homedir(), ".a3dock");
  const instance = config.instanceId;
  gateway(config.secret, template, directory, { instance }).listen(3777, host);
  if (!template) {
    // A program already on this port must not take the private gateway down with it.
    gateway(config.secret, false, directory, { instance, publicOnly: true })
      .on("error", (error) => console.error("public ingress: " + error.message))
      .listen(PUBLIC_PORT, host);
  }
}
