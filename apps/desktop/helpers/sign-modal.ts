import { $ } from "bun";

// Tauri seals resources in the app signature but doesn't sign executables in Resources.
if (process.platform === "darwin") {
  const identity = process.env.APPLE_SIGNING_IDENTITY || "-";
  const timestamp = identity === "-" ? "--timestamp=none" : "--timestamp";
  const helper = "src-tauri/helpers/modal-client";
  await $`codesign --force --sign ${identity} --options runtime ${timestamp} --entitlements src-tauri/Entitlements.plist ${helper}`;
  await $`codesign --verify --strict ${helper}`;
  // An empty request must reach the helper's credential check and exit normally.
  const result = Bun.spawnSync([helper], { stdin: Buffer.from("{}") });
  if (result.exitCode !== 1 || result.signalCode || result.stderr.length) {
    throw new Error("Signed Modal helper failed its startup check");
  }
}
