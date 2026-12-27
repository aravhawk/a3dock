// Isolate the Linux guest in a child process. Drive its normal polling loop without
// sleeping for five hours, touching a live T3 server or depending on host CPU load.
import fs from "node:fs";
import { syncBuiltinESMExports } from "node:module";

const read = fs.readFileSync;
fs.readFileSync = (path, ...args) => path === "/proc/stat" ? "cpu 0 0 0 100 0\n" : read(path, ...args);
syncBuiltinESMExports();

let busy = false;
let time = Date.now();
Date.now = () => time;
globalThis.fetch = async (url) => {
  if (url !== "http://127.0.0.1:3773/api/orchestration/shell") throw new Error("Unexpected request");
  return Response.json({ threads: busy ? [{ id: "working", status: "running" }] : [] });
};

const delay = globalThis.setTimeout;
globalThis.setTimeout = (fn, ms, ...args) => {
  if (fn.name !== "loop" || ms !== 5000) return delay(fn, ms, ...args);
  process.once("message", ({ advance, working }) => {
    time += advance;
    busy = working;
    fn();
  });
  process.send("tick");
};
