import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const driver = fileURLToPath(new URL("../src-tauri/src/cloud/containers.sh", import.meta.url));
const owner = "0123456789abcdef";
const name = "a3dock-0123456789abcdef";
const id = "a".repeat(64);
const image = "sha256:" + "b".repeat(64);

// Use a closed PATH. Even a developer with Docker running cannot touch real containers.
function fixture(t, engine) {
  const dir = mkdtempSync(join(tmpdir(), "a3dock-engine-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const log = join(dir, "commands");
  symlinkSync("/usr/bin/awk", join(dir, "awk"));
  writeFileSync(join(dir, engine), `#!/bin/bash
printf '%s\\n' "$*" >>"$LOG"
case "$1" in
  ps)
    [[ "$*" == *"--filter label=dev.a3dock.owner=$OWNER"* ]] || exit 87
    if [ "$MODE" = error ]; then exit 17; fi
    if [ "$MODE" = empty ]; then exit 0; fi
    if [[ "$*" == *" -q "* ]]; then echo "$ID"
    elif [ "$MODE" = ambiguous ]; then echo "$ID $NAME"; echo "$ID $NAME"
    else echo "$ID $NAME"; fi ;;
  inspect)
    if [[ "$*" == *".Name"* ]]; then echo "/$NAME running 2000000000 4294967296"
    else echo "4000000000 8589934592"; fi ;;
  image) if [ "$MODE" = foreign ]; then echo "someone-else"; else echo "$OWNER"; fi ;;
  exec) read -r line; echo "$line" ;;
  port) echo "127.0.0.1:40850" ;;
  commit) echo "$IMAGE" ;;
  info|run|update|stop|start|rm) ;;
  *) exit 91 ;;
esac
`, { mode: 0o700 });
  return (args, mode = "", status = 0) => {
    writeFileSync(log, "");
    const result = spawnSync("/bin/bash", [driver, owner, ...args], {
      input: "echo hello\n", encoding: "utf8",
      env: { PATH: dir, ID: id, OWNER: owner, NAME: name, LOG: log, IMAGE: image, MODE: mode },
    });
    assert.equal(result.status, status, args.join(" ") + " " + result.stderr);
    return { output: result.stdout.trim(), commands: readFileSync(log, "utf8").trim().split("\n") };
  };
}

for (const engine of ["docker", "podman"]) {
  test(`${engine} isolates each SSH sandbox and uses its immutable ID for lifecycle operations`, (t) => {
    const run = fixture(t, engine);
    assert.deepEqual(run(["check"]).commands, ["info"]);
    const launch = run(["create", name, "2", "4", "node:24-bookworm"]).commands[0];
    assert.ok(launch.includes("--label dev.a3dock.owner=" + owner));
    assert.ok(launch.includes("--cpus 2 --memory 4g --memory-swap 4g --publish 127.0.0.1::3777"));
    assert.ok(!launch.includes("--privileged") && !launch.includes("--volume"));
    assert.equal(run(["list"]).output, "/" + name + " running 2000000000 4294967296");
    assert.equal(run(["exec", name]).output, "echo hello");
    assert.ok(run(["exec", name]).commands.at(-1).endsWith(id + " bash -s"));
    assert.equal(run(["port", name]).output, "127.0.0.1:40850");
    const resize = run(["resize", name, "4", "8"]);
    assert.equal(resize.commands[1], "update --cpus 4 --memory 8g --memory-swap 8g " + id);
    assert.equal(resize.output, "4000000000 8589934592");
    assert.equal(run(["sleep", name]).commands.at(-1), "stop --time 30 " + id);
    assert.equal(run(["start", name]).commands.at(-1), "start " + id);
    assert.equal(run(["snapshot", name]).output, image);
    assert.ok(run(["create", "a3dock-base-0123456789abcdef", "2", "4", image]).commands[1].includes(image));
    assert.equal(run(["delete", name]).commands.at(-1), "rm -f " + id);
  });

  test(`${engine} never accepts a host name, foreign image or unconfirmed deletion`, (t) => {
    const run = fixture(t, engine);
    assert.deepEqual(run(["delete", "host"], "", 2).commands, [""]);
    assert.deepEqual(run(["create", name, "2", "4", "other"], "", 2).commands, [""]);
    assert.equal(run(["create", name, "2", "4", image], "foreign", 2).commands.length, 1);
    for (const [mode, status] of [["empty", 0], ["error", 1], ["ambiguous", 2]]) {
      const attempt = run(["delete", name], mode, status);
      assert.equal(attempt.commands.length, 1);
      assert.match(attempt.commands[0], /^ps /);
    }
    assert.equal(run(["start", name], "empty", 3).commands.length, 1);
  });
}
