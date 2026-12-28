import test from "node:test";
import assert from "node:assert/strict";
import { createServer, request } from "node:http";
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { gateway } from "../src-tauri/src/machine/gateway.mjs";

const key = "fixture-secret-".repeat(4);

async function listen(t, server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  return server.address().port;
}

test("gateway rejects missing authentication, protected ports and malformed targets", async t => {
  const port = await listen(t, gateway(key));
  for (const [token, target] of [["", 3773], [key, 22], [key, 3777], [key, 49983], [key, "3773/"]]) {
    const response = await fetch("http://127.0.0.1:" + port, {
      headers: { "x-a3dock-key": token, "x-a3dock-port": String(target) },
    });
    assert.equal(response.status, 403);
  }
});

test("HTTP streams to the chosen port without disclosing edge credentials", async t => {
  let value;
  const destination = await listen(t, createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    value = { headers: req.headers, url: req.url, body };
    res.writeHead(200, {
      "Content-Type": "application/json; charset=utf-8",
      "X-Content-Type-Options": "nosniff",
    });
    res.end('{"ok":true}');
  }));
  const port = await listen(t, gateway(key));
  const response = await fetch("http://127.0.0.1:" + port + "/items?sort=asc", {
    method: "POST",
    headers: {
      "x-a3dock-key": key,
      "x-a3dock-port": String(destination),
      "x-a3dock-authorization": "Bearer t3",
      "x-daytona-preview-token": "hidden",
      "x-blaxel-authorization": "hidden",
      "e2b-traffic-access-token": "hidden",
      "authorization": "Bearer hidden",
      cookie: "_port_auth=hidden",
    },
    body: "body",
  });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "application/json; charset=utf-8");
  assert.equal(response.headers.get("x-content-type-options"), "nosniff");
  assert.deepEqual(await response.json(), { ok: true });
  assert.equal(value.headers.authorization, "Bearer t3");
  assert.equal(value.url, "/items?sort=asc");
  assert.equal(value.body, "body");
  assert.ok(!JSON.stringify(value).includes("hidden"));
  assert.ok(!JSON.stringify(value).includes(key));
});

test("gateway passes an HTTP upgrade and duplex bytes", { timeout: 5000 }, async t => {
  const echo = createServer();
  echo.on("upgrade", (req, socket) => {
    assert.equal(req.headers.authorization, "Bearer rpc");
    assert.equal(req.headers["x-a3dock-key"], undefined);
    socket.write("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
    socket.pipe(socket);
    t.after(() => socket.destroy());
  });
  const destination = await listen(t, echo);
  const port = await listen(t, gateway(key));
  const call = request({
    host: "127.0.0.1", port, path: "/ws?client=desktop",
    headers: { "x-a3dock-key": key, "x-a3dock-port": destination, "x-a3dock-authorization": "Bearer rpc",
      Connection: "Upgrade", Upgrade: "websocket" },
  });
  call.end();
  const [, socket] = await once(call, "upgrade");
  t.after(() => socket.destroy());
  socket.write(Buffer.from([0, 1, 255]));
  const [data] = await once(socket, "data");
  assert.deepEqual([...data], [0, 1, 255]);
});

test("template gateway limits access to the login relay and the selected terminal socket", async t => {
  // Darwin limits the full Unix socket path to 104 bytes. Use a relative
  // socket path under this test's private temporary directory.
  const dir = mkdtempSync(join(tmpdir(), "a3dock-gateway-"));
  const previous = process.cwd();
  process.chdir(dir);
  const terminals = [];
  t.after(() => {
    for (const server of terminals) {
      server.closeAllConnections();
      server.close();
    }
    process.chdir(previous);
    rmSync(dir, { recursive: true, force: true });
  });
  const port = await listen(t, gateway(key, true, "."));
  const visit = (target, session = "") => fetch("http://127.0.0.1:" + port, {
    headers: { "x-a3dock-key": key, "x-a3dock-port": String(target), "x-a3dock-terminal": session },
  });
  for (const session of ["", "wrong", "123456789012345/", "../1234567890123"]) {
    assert.equal((await visit(3778, session)).status, 403);
  }
  for (const target of [3773, 3774, 3775, 3777, 4173, 8080]) {
    assert.equal((await visit(target, "abc123def456ghi7")).status, 403);
  }
  const sessions = ["abc123def456ghi7", "0123456789abcdef"];
  for (const session of sessions) {
    const server = createServer((req, res) => {
      assert.equal(req.headers["x-a3dock-key"], undefined);
      assert.equal(req.headers["x-a3dock-terminal"], undefined);
      res.end(session);
    });
    terminals.push(server);
    server.listen("terminal-" + session + ".sock");
    await once(server, "listening");
  }
  const responses = await Promise.all(sessions.map(async id => (await visit(3778, id)).text()));
  assert.deepEqual(responses, sessions);
  assert.equal((await visit(3778, "unopened00000000")).status, 502);
});
