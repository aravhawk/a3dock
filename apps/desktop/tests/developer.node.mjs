import test from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { apply } from "../src-tauri/src/machine/developer.mjs";

function home(t) {
  const dir = mkdtempSync(join(tmpdir(), "a3dock-onboard-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(join(dir, ".a3dock"), { mode: 0o700 });
  return dir;
}

test("API keys stay out of command arguments, shell history and Git settings", (t) => {
  const root = home(t);
  const calls = [];
  const config = {
    githubToken: "token-gh", codexKey: "token-openai", claudeKey: "token-anthropic",
    gitName: "A. Name", gitEmail: "example@invalid",
  };
  apply(root, config, (program, args, input, env) => calls.push({ program, args, input, env }));
  assert.equal(calls.find((c) => c.program === "codex").input, "token-openai\n");
  assert.equal(calls.find((c) => c.program === "gh").env.GH_TOKEN, "token-gh");
  for (const { args } of calls) assert.doesNotMatch(args.join(" "), /token-/);
  for (const file of [".profile", ".bashrc"]) assert.doesNotMatch(readFileSync(join(root, file), "utf8"), /token-/);
  const env = join(root, ".a3dock/developer.env");
  assert.match(readFileSync(env, "utf8"), /export ANTHROPIC_API_KEY='token-anthropic'/);
  assert.equal(statSync(env).mode & 0o777, 0o600);
  assert.ok(calls.some((c) => c.args.includes("user.name") && c.args.includes("A. Name")));
});

test("keep existing authorizations, protect SSH files and generate a new machine signing identity", (t) => {
  const root = home(t);
  mkdirSync(join(root, ".ssh"));
  const file = join(root, ".ssh/authorized_keys");
  writeFileSync(file, "ssh-ed25519 EXISTING\n");
  const publicKey = "ssh-ed25519 TEST";
  apply(root, { publicKey, signCommits: true }, (program, args) => {
    if (program === "ssh-keygen") writeFileSync(args.at(-1), "fixture");
  });
  apply(root, { publicKey });
  assert.deepEqual(readFileSync(file, "utf8").split("\n").filter(Boolean), ["ssh-ed25519 EXISTING", publicKey]);
  assert.equal(statSync(file).mode & 0o777, 0o600);
  assert.equal(statSync(join(root, ".ssh")).mode & 0o777, 0o700);
  assert.equal(statSync(join(root, ".ssh/a3dock_signing")).mode & 0o777, 0o600);
  assert.throws(() => apply(root, { publicKey: "ssh-ed25519 TEST\nbad" }));
});

test("reapplying a saved profile updates the environment while preserving the signing identity", t => {
  const root = home(t);
  let generated = 0;
  const run = (program, args) => {
    if (program === "ssh-keygen") {
      generated++;
      writeFileSync(args.at(-1), "fixture-" + generated);
    }
  };
  for (const claudeKey of ["first", "second"]) apply(root, { claudeKey, signCommits: true }, run);
  assert.equal(generated, 1);
  assert.equal(readFileSync(join(root, ".ssh/a3dock_signing"), "utf8"), "fixture-1");
  assert.equal(readFileSync(join(root, ".a3dock/developer.env"), "utf8"), "export ANTHROPIC_API_KEY='second'\n");
  for (const name of [".bashrc", ".profile"]) {
    assert.equal(readFileSync(join(root, name), "utf8").split("# a3dock").length, 2);
  }
});
