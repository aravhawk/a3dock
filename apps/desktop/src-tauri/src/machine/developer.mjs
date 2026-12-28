// One-shot guest setup. Read the explicitly supplied profile from stdin. No
// credentials are passed in argv or echoed, even if a vendor tool fails.
import { spawnSync } from "node:child_process";
import { appendFileSync, chmodSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

function run(program, args, input, env) {
  const result = spawnSync(program, args, { input, env, timeout: 30000, stdio: ["pipe", "ignore", "ignore"] });
  if (result.status !== 0) throw new Error("Developer setup failed");
}

function addLine(path, line) {
  const text = existsSync(path) ? readFileSync(path, "utf8") : "";
  if (!text.split("\n").includes(line)) appendFileSync(path, "\n" + line + "\n", { mode: 0o600 });
}

export function apply(home, config, invoke = run) {
  const { claudeKey, codexKey, githubToken, gitName, gitEmail, publicKey, signCommits } = config;
  const dir = join(home, ".a3dock");
  const ssh = join(home, ".ssh");
  const environment = {};
  if (claudeKey) environment.ANTHROPIC_API_KEY = claudeKey;
  if (codexKey) environment.OPENAI_API_KEY = codexKey;
  if (githubToken) environment.GH_TOKEN = githubToken;
  const entries = Object.entries(environment);
  if (entries.length) {
    if (entries.some(([, value]) => typeof value !== "string" || !/^[!-~]+$/.test(value))) throw new Error("Invalid key");
    const file = join(dir, "developer.env");
    const text = entries.map(([name, value]) => "export " + name + "='" + value.replaceAll("'", "'\\''") + "'\n").join("");
    writeFileSync(file + ".new", text, { mode: 0o600, flag: "wx" });
    renameSync(file + ".new", file);
    const line = '[ ! -r "$HOME/.a3dock/developer.env" ] || . "$HOME/.a3dock/developer.env" # a3dock';
    addLine(join(home, ".profile"), line);
    addLine(join(home, ".bashrc"), line);
  }
  if (codexKey) invoke("codex", ["login", "--with-api-key"], codexKey + "\n");
  if (githubToken) invoke("gh", ["auth", "setup-git", "--hostname", "github.com"], undefined, { ...process.env, GH_TOKEN: githubToken });
  const git = (key, value) => invoke("git", ["config", "--global", "--replace-all", key, value]);
  if (gitName && gitEmail) {
    git("user.name", gitName);
    git("user.email", gitEmail);
  }
  if (publicKey || signCommits) {
    mkdirSync(ssh, { recursive: true, mode: 0o700 });
    chmodSync(ssh, 0o700);
  }
  if (publicKey) {
    if (!/^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)) [A-Za-z0-9+/]+=*$/.test(publicKey)) throw new Error("Invalid public key");
    const authorized = join(ssh, "authorized_keys");
    addLine(authorized, publicKey);
    chmodSync(authorized, 0o600);
  }
  if (signCommits) {
    const key = join(ssh, "a3dock_signing");
    // Re-sync must not replace the machine's existing signing identity.
    if (!existsSync(key)) invoke("ssh-keygen", ["-q", "-t", "ed25519", "-N", "", "-C", "A3Dock signing", "-f", key]);
    chmodSync(key, 0o600);
    git("gpg.format", "ssh");
    git("user.signingkey", key);
    git("commit.gpgsign", "true");
  }
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  try {
    process.umask(0o077);
    apply(homedir(), JSON.parse(readFileSync(0, "utf8")));
  } catch {
    process.exitCode = 1;
  }
}
