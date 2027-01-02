// Outside MCP clients reaching T3 through the guest gateway, once for every provider in the
// catalog: its edge rewrites Host and adds its own headers, and T3 must still name only the
// public origin. By default T3 is a stand-in that derives its URLs as T3 does
// (apps/server/src/requestUrl.ts, auth/McpOAuth.ts). A3DOCK_T3=<t3 binary> runs the same
// flow against a real `t3 serve`.
import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, request } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gateway, PUBLIC_PORT } from "../src-tauri/src/machine/gateway.mjs";

const providers = JSON.parse(readFileSync(new URL("../src/providers.json", import.meta.url), "utf8"));
const key = "fixture-secret-".repeat(4);

/** The public origin each adapter returns (cloud/tests.rs), and what its edge does to a request. */
const EDGES = {
  agent37: { origin: "https://abc123.agent37.app", headers: { host: "10.90.96.247:3773", "x-forwarded-proto": "http" } },
  blaxel: { origin: "https://abc.preview.bl.run", headers: { host: "0.0.0.0:3777", "x-blaxel-request-id": "r" } },
  boat: { origin: "https://box-3779.on.boat.dev", headers: { host: "localhost:3779", "x-forwarded-host": "evil.example" } },
  daytona: { origin: "https://3779-box.proxy.daytona.works", headers: { host: "172.20.0.2:3779", "x-daytona-trace": "t" } },
  e2b: { origin: "https://3777-box.e2b.app", headers: { host: "169.254.0.21:3777", "e2b-sandbox-id": "box" } },
  instabox: { origin: "https://3779-box.instabox.app", headers: { host: "127.0.0.1:3779", forwarded: "for=10.0.0.1" } },
  modal: { origin: "https://abc.modal.host", headers: { host: "10.0.0.5:3777", "x-forwarded-for": "100.64.0.1" } },
  sprites: { origin: "https://box-a1.sprites.app", headers: { host: "[fdf::1]:3777", "x-forwarded-proto": "http" } },
  vercel: { origin: "https://sb-abc.vercel.run", headers: { host: "127.0.0.1:3777", "x-vercel-id": "iad1" } },
};
const publicProviders = providers.filter((p) => p.capabilities.mcpAccess).map((p) => p.id);

async function listen(t, server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  return server.address().port;
}

/** T3's MCP OAuth as far as URLs and audiences go: everything derives from Host + proto. */
function fakeT3(seen) {
  const clients = new Map(), codes = new Map(), tokens = new Map();
  return createServer(async (req, res) => {
    seen.push(req.headers);
    let body = "";
    for await (const chunk of req) body += chunk;
    const proto = req.headers["x-forwarded-proto"] === "https" ? "https" : "http";
    const origin = new URL(`${proto}://${req.headers.host}`).origin;
    const resource = origin + "/mcp";
    const url = new URL(req.url, origin);
    const send = (status, value, headers = {}) => {
      res.writeHead(status, { "content-type": "application/json", ...headers });
      res.end(value === undefined ? "" : JSON.stringify(value));
    };
    if (url.pathname === "/.well-known/oauth-authorization-server") {
      return send(200, {
        issuer: origin,
        ...Object.fromEntries(["authorization", "token", "registration", "revocation"].map((name) =>
          [`${name}_endpoint`, `${origin}/oauth/mcp/${{ authorization: "authorize", token: "token", registration: "register", revocation: "revoke" }[name]}`])),
      });
    }
    if (url.pathname.startsWith("/.well-known/oauth-protected-resource")) {
      return send(200, { resource, authorization_servers: [origin] });
    }
    if (url.pathname === "/oauth/mcp/register") {
      const client_id = randomUUID();
      clients.set(client_id, JSON.parse(body).redirect_uris);
      return send(201, { client_id });
    }
    if (url.pathname === "/oauth/mcp/authorize") {
      return send(302, undefined, { location: "/connect-agent" + url.search });
    }
    if (url.pathname === "/oauth/mcp/decision") {
      const { authorization: a } = JSON.parse(body);
      if (a.resource !== resource || !clients.get(a.client_id)?.includes(a.redirect_uri)) return send(400, {});
      const code = randomUUID();
      codes.set(code, { ...a, resource });
      return send(200, { redirectTo: `${a.redirect_uri}?code=${code}&iss=${encodeURIComponent(origin)}` });
    }
    if (url.pathname === "/oauth/mcp/token") {
      const form = new URLSearchParams(body);
      const pending = codes.get(form.get("code"));
      const challenge = createHash("sha256").update(form.get("code_verifier") ?? "").digest("base64url");
      if (!pending || pending.resource !== resource || form.get("resource") !== resource || pending.code_challenge !== challenge) {
        return send(400, { error: "invalid_grant" });
      }
      const access_token = randomUUID();
      tokens.set(access_token, resource);
      return send(200, { access_token, token_type: "Bearer", expires_in: 60 });
    }
    if (url.pathname === "/mcp") {
      if (tokens.get(req.headers.authorization?.slice(7)) !== resource) {
        return send(401, { error: "invalid_mcp_credential" }, {
          "www-authenticate": `Bearer resource_metadata="${origin}/.well-known/oauth-protected-resource/mcp"`,
        });
      }
      const call = JSON.parse(body);
      if (call.id === undefined) return send(202);
      const result = call.method === "initialize"
        ? { serverInfo: { name: "T3 Code" } }
        : { tools: [{ name: "t3_thread_start" }] };
      return send(200, { jsonrpc: "2.0", id: call.id, result }, { "mcp-session-id": "s" });
    }
    send(200, { path: url.pathname });
  });
}

/** A real `t3 serve`, and a maker of its sign-in codes. */
async function realT3(t, binary) {
  const home = mkdtempSync(join(tmpdir(), "a3dock-t3-"));
  const probe = createServer().listen(0, "127.0.0.1");
  await once(probe, "listening");
  const { port } = probe.address();
  probe.close();
  const child = spawn(binary, ["serve", "--no-browser", "--host", "127.0.0.1", "--port", String(port), "--base-dir", home], { stdio: "ignore" });
  t.after(async () => {
    child.kill();
    await once(child, "exit");
    rmSync(home, { recursive: true, force: true });
  });
  for (let i = 0; ; i++) {
    if (await fetch(`http://127.0.0.1:${port}/.well-known/t3/environment`).then((r) => r.ok, () => false)) break;
    assert.ok(i < 200, "t3 serve did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const code = () => JSON.parse(execFileSync(binary, ["auth", "pairing", "create", "--json", "--base-dir", home,
    "--scope", "orchestration:read", "--scope", "orchestration:operate"], { encoding: "utf8" }).replace(/^[^{]*/, "")).credential;
  return { port, code };
}

/** A request as the provider's edge delivers it: Node's fetch cannot set Host. */
function through(port, edge, path, { method = "GET", headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = request({ host: "127.0.0.1", port, path, method, headers: { ...headers, ...edge } }, async (res) => {
      let text = "";
      for await (const chunk of res) text += chunk;
      const data = text.startsWith("{") ? text : text.split("\n").find((l) => l.startsWith("data:"))?.slice(5);
      resolve({ status: res.statusCode, headers: res.headers, json: data ? JSON.parse(data) : undefined });
    });
    req.on("error", reject);
    req.end(body);
  });
}

async function signInAndListTools(port, { origin, headers: edge }, code) {
  const call = (path, init) => through(port, edge, path, init);
  const post = (path, value, headers = {}) => call(path, { method: "POST", body: JSON.stringify(value), headers: { "content-type": "application/json", ...headers } });
  const resource = origin + "/mcp";
  const onlyPublic = (value) => {
    for (const url of JSON.stringify(value).match(/https?:\/\/[^"\\ ]+/g) ?? []) assert.ok(url.startsWith(origin), url);
  };

  const refused = await post("/mcp", { jsonrpc: "2.0", id: 0, method: "initialize" });
  assert.equal(refused.status, 401);
  assert.equal(refused.headers["www-authenticate"], `Bearer resource_metadata="${origin}/.well-known/oauth-protected-resource/mcp"`);

  const server = (await call("/.well-known/oauth-authorization-server")).json;
  assert.equal(server.issuer, origin);
  onlyPublic(server);
  for (const path of ["/.well-known/oauth-protected-resource", "/.well-known/oauth-protected-resource/mcp"]) {
    const metadata = (await call(path)).json;
    assert.equal(metadata.resource, resource);
    assert.deepEqual(metadata.authorization_servers, [origin]);
  }

  const redirect_uri = "http://127.0.0.1:9/callback";
  const registered = await post("/oauth/mcp/register", { redirect_uris: [redirect_uri], client_name: "outside" });
  assert.equal(registered.status, 201);
  const verifier = "v".repeat(64);
  const authorization = {
    response_type: "code", client_id: registered.json.client_id, redirect_uri, resource,
    code_challenge: createHash("sha256").update(verifier).digest("base64url"), code_challenge_method: "S256",
  };
  const authorize = await call("/oauth/mcp/authorize?" + new URLSearchParams(authorization));
  assert.equal(authorize.status, 302);
  assert.ok(authorize.headers.location.startsWith("/connect-agent?"), authorize.headers.location);
  const decided = await post("/oauth/mcp/decision", { authorization, decision: { _tag: "pairing-code", access: "read-only", code } });
  assert.equal(decided.status, 200, JSON.stringify(decided.json));
  const back = new URL(decided.json.redirectTo);
  assert.equal(back.searchParams.get("iss"), origin);
  const token = await call("/oauth/mcp/token", {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({
      grant_type: "authorization_code", code: back.searchParams.get("code"), redirect_uri, resource,
      client_id: registered.json.client_id, code_verifier: verifier,
    }).toString(),
  });
  assert.equal(token.status, 200, JSON.stringify(token.json));

  const auth = { authorization: "Bearer " + token.json.access_token, accept: "application/json, text/event-stream" };
  const opened = await post("/mcp", {
    jsonrpc: "2.0", id: 1, method: "initialize",
    params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "outside", version: "1" } },
  }, auth);
  assert.equal(opened.status, 200);
  const session = { ...auth, "mcp-session-id": opened.headers["mcp-session-id"] };
  await post("/mcp", { jsonrpc: "2.0", method: "notifications/initialized" }, session);
  const listed = await post("/mcp", { jsonrpc: "2.0", id: 2, method: "tools/list", params: {} }, session);
  assert.equal(listed.status, 200);
  assert.ok(listed.json.result.tools.length > 0);
}

test("every provider with a public address has an edge to test here", () => {
  assert.deepEqual([...publicProviders].sort(), Object.keys(EDGES).sort());
});

test("outside MCP clients sign in and list tools behind every provider's edge", async (t) => {
  const seen = [];
  const t3 = process.env.A3DOCK_T3
    ? await realT3(t, process.env.A3DOCK_T3)
    : { port: await listen(t, fakeT3(seen)), code: () => "PAIRING" };
  for (const id of publicProviders) {
    await t.test(id, async (t) => {
      const edge = EDGES[id];
      const directory = mkdtempSync(join(tmpdir(), "a3dock-ingress-"));
      t.after(() => rmSync(directory, { recursive: true, force: true }));
      writeFileSync(join(directory, "public-access.json"), JSON.stringify({ instance: id, origin: edge.origin }));
      // Both listeners: providers with one port per machine reach the keyed one.
      for (const publicOnly of [false, true]) {
        const port = await listen(t, gateway(key, false, directory, { instance: id, publicOnly, t3Port: t3.port }));
        await signInAndListTools(port, edge, t3.code());
      }
    });
  }
  for (const headers of seen) {
    for (const name of Object.keys(headers)) {
      assert.ok(!/^(x-a3dock-|x-blaxel-|x-daytona-|x-vercel-|e2b-|x-forwarded-host|forwarded)/.test(name), name);
    }
    assert.equal(headers["x-forwarded-for"], "192.0.2.1");
  }
});

test("the public ingress stays shut until this machine is published, and serves only MCP", async (t) => {
  const seen = [];
  const t3Port = await listen(t, fakeT3(seen));
  const directory = mkdtempSync(join(tmpdir(), "a3dock-ingress-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const port = await listen(t, gateway(key, false, directory, { instance: "box", t3Port }));
  const only = await listen(t, gateway(key, false, directory, { instance: "box", publicOnly: true, t3Port }));
  const write = (access) => writeFileSync(join(directory, "public-access.json"), JSON.stringify(access));
  const status = async (path, target = port, headers = {}) => (await through(target, headers, path)).status;

  const metadata = "/.well-known/oauth-authorization-server";
  assert.equal(await status(metadata), 403, "nothing written");
  write({ instance: "another", origin: "https://box.example" });
  assert.equal(await status(metadata), 403, "a disk copied from another machine");
  write({ instance: "box", origin: "http://box.example" });
  assert.equal(await status(metadata), 403, "not https");
  assert.equal(seen.length, 0);

  write({ instance: "box", origin: "https://box.example" });
  assert.equal(await status(metadata), 200);
  for (const path of ["/", "/ws", "/api/projects", "/oauth/token", "/pair", "/assets/../api/projects",
    "/assets/%2e%2e/api/projects", "/assets//x", "//mcp"]) {
    assert.ok([403, 404].includes(await status(path)), path);
    assert.ok([403, 404].includes(await status(path, only)), path);
  }
  // A key, right or wrong, never falls back to public access; the public port ignores keys.
  assert.equal(await status(metadata, port, { "x-a3dock-key": "wrong" }), 403);
  assert.equal(await status(metadata, only, { "x-a3dock-key": key, "x-a3dock-port": "3774" }), 403);

  write({ instance: "box", origin: "https://box.example", full: true });
  assert.equal(await status("/api/projects"), 200, "the direct link reaches all of T3");

  const template = await listen(t, gateway(key, true, directory, { instance: "box", t3Port }));
  assert.equal(await status(metadata, template), 403, "a template builder is never public");
  assert.equal(PUBLIC_PORT, 3779);
});
