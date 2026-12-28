// A single authenticated port for providers with session-specific ingress. T3, the
// watchdog and browser sign-in callbacks stay on loopback. Never forward a vendor key.
import { timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer, request } from "node:http";
import { homedir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

export function gateway(secret, template = false, directory = join(homedir(), ".a3dock")) {
  const key = Buffer.from(secret);
  if (key.length < 32) throw new Error("Missing gateway key");

  function target(req) {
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
    const options = target(req);
    if (!options) return res.writeHead(403).end();
    const upstream = request(options, (remote) => {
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
    const options = target(req);
    if (!options) return client.destroy();
    const upstream = request(options);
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
  gateway(config.secret, template).listen(3777, config.loopbackOnly ? "127.0.0.1" : "0.0.0.0");
}
