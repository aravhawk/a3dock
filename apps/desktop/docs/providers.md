# Cloud providers

Choose **Add provider** from the account menu or Settings. The picker shows what sleep keeps, how long a session can run and what can still cost money. Select a row for pricing, wake behavior and authentication. You can name several accounts on the same provider. Switching accounts leaves the other local proxies and their sleep checks running.

## Provider matrix

All ten adapters implement the same machine, template, terminal and project actions. The table describes how each provider carries them out. Check the dashboard for current plan limits, retention and pricing. The picker describes a single uninterrupted session. A machine can have multiple sessions.

| Provider | Connect with | Sleep and wake | Template storage | Size changes | Spending source |
| --- | --- | --- | --- | --- | --- |
| [Agent37](https://www.agent37.com/docs/agents-api/instances/sleep) | Workspace API key | VM memory checkpoint or cold boot | Private workspace snapshot | VM resize and home disk growth | Usage and prepaid wallet |
| [Blaxel](https://docs.blaxel.ai/api-reference/compute/update-sandbox) | API key and workspace | Standby and data-plane wake | [Snapshot fork](https://docs.blaxel.ai/Sandboxes/Fork) | Guest work profile to preserve sandbox state | Observed runtime |
| [Boat](https://docs.boat.dev/openapi/boat-v1.yaml) | API key | Archive to retained disk and resume | Saved snapshot name | Machine class on resume | Per-sandbox usage and account wallet |
| [Custom SSH / Hetzner](https://docs.hetzner.com/cloud/billing/faq/) | Trusted OpenSSH host alias | Stop and start the owned container | Host-local container image | Container CPU and memory limits | Observed runtime |
| [Daytona](https://www.daytona.com/docs/linux-sandboxes) | Workspace API key | Linux VM pause and resume | Disk snapshot | Subject to V2 class support | Observed runtime |
| [E2B](https://docs.e2b.dev/openapi-public.yaml) | API key | Pause and reconnect | Template alias or disk snapshot | Resources on resume for resizable templates, guest profile for fixed shapes | Observed runtime |
| [Fly.io Sprites](https://docs.fly.io/sprites/api/2026-12-01/openapi.json) | Sprites 2 token | Suspend or restart from disk | Fork a checkpoint from a retained Sprite | CPU and RAM configuration with cold restart | Metered estimate and provider limit |
| [InstaBox](https://api.instabox.sh/v1/openapi.json) | Workspace API key or OAuth | Suspend and resume | Workspace snapshot | Eligible VM sizes, online data disk growth, guest profile for free machines | Metered estimate and workspace credits |
| [Modal](https://modal.com/docs/guide/sandbox-snapshots) | Token ID and secret | Save the filesystem, end the session and restore into a new sandbox | Modal image | Restore at the new size | Observed runtime |
| [Vercel Sandbox](https://vercel.com/docs/sandbox/concepts/persistent-sandboxes) | Access token and project ID | Stop and resume a persistent named sandbox | Snapshot ID | Update resources and start a new session | Observed runtime |

Memory resume can preserve a running process. A disk restore preserves files and restarts the T3 services. Save your work before operations that can restart the machine. Provider timeouts can interrupt work even with **Stay awake** on. Open connections can also extend the time you pay for. Storage, snapshots, retention and host or plan charges can continue through sleep.

## Connection notes

- **Agent37** uses its private edge. An existing installation keeps its key, pairing and earlier base environment. New setups use **Templates**. Its [public ports](https://www.agent37.com/docs/agents-api/public-ports.md) give each machine an optional **direct link**: a permanent HTTPS address for T3 that a phone pairs with by QR code, with no T3 account. A request there wakes a sleeping machine. Turn it off in the machine's details to delete the address. Blaxel (previews), Daytona, Boat and InstaBox offer the direct link too; on Daytona, Boat and InstaBox it works only while the machine is awake.
- **Blaxel** requires a workspace name and an image running [sandbox-api](https://docs.blaxel.ai/Sandboxes/Processes). Its memory update can reset the sandbox. A3Dock applies a guest profile on existing machines.
- **Boat** uses the v1 HTTPS API. The original CLI flow in [the t3boat history](https://github.com/aravhawk/a3dock/blob/5a6d2c0/apps/desktop/src-tauri/src/boat.rs) requested no auto-stop and retried only the trial limit. The adapter preserves that rule, requests disk retention and recognizes a completed archive as stopped. Save important changes before the retention window ends.
- **InstaBox** uses workspace machines with private ports. Personal-only machines cannot use OAuth or snapshots. Only save sign-ins on a workspace you trust. The API accepts a workspace API key or a [public desktop OAuth client](https://instabox.sh/docs/security/oauth-apps). Use a registered `ibapp_` client ID, or configure `INSTABOX_OAUTH_CLIENT_ID`. Register the loopback callback `http://127.0.0.1/callback` with dynamic ports. Allow `machines:read`, `machines:write`, `machines:delete`, `images:read` and `images:write`. The browser grants access with PKCE. A3Dock verifies the issuer and state and rotates the grant in Keychain. For [Org Secrets](https://instabox.sh/blog/secrets), select secret names when launching a machine. The provider manages their values.
- **Custom SSH / Hetzner** uses a trusted host alias, non-interactive OpenSSH authentication, strict host key checking and root or passwordless sudo. Install Docker or Podman on the Linux host. Each machine has its own CPU and RAM limits, filesystem and loopback port. Deletion removes the owned container. The host and its bill remain yours. Earlier direct attachments still detach safely.
- **Daytona** uses persistent V2 Linux sandboxes and named images. A3Dock requests a pause after 30 minutes idle or 24 hours of runtime, even if the sandbox is busy at the 24-hour mark. The V2 resize endpoint currently supports stopped macOS sandboxes only. Linux CPU, memory and disk resize remain blocked upstream.
- **E2B compatible** accepts an HTTPS API origin tied to its own profile. For [Minitap Machines](https://www.minitap.ai/docs/machines/guides/migrate-from-e2b), enter `https://api.machines.minitap.ai` and a Minitap key. Use a named template built on that host. Paused storage is billed and paused machines expire after 30 days. Other compatible deployments must implement the same list, connect, pause, authenticated envd and protected traffic APIs. On a compatible host without the E2B snapshot API, save a portable template and specify a trusted host-local image at launch.
- **Sprites** requires Sprites 2 with the `2026-12-01` API. A saved checkpoint belongs to its source Sprite. Deleting the source in the provider dashboard can invalidate the template.
- **Modal** uses the bundled SDK helper. A3Dock records a confirmed filesystem image before terminating the session. The logical machine, local pairing and ports survive the next restore. An unexpected provider timeout can still destroy uncheckpointed work. Keep important files backed up. After a restore, the next confirmed stop or deletion releases the old sleep image. Failed cleanup retries without deleting saved templates.
- **Vercel** uses persistent named sandboxes. The current session stops on sleep. Resume starts a new session from disk, with new routes.

The portable guest needs Bash, root access, Linux x86-64 or ARM64, outbound access for package downloads, and a provider that permits background processes and WebSockets. Debian or Ubuntu images are preferred. The installer also handles RPM images with dnf. Bring your own compatible image where the default lacks the required guest features. A private route must reach the gateway on port 3777. Keep other service ports private.

**Outside MCP clients** can use every provider except Sprites and Custom SSH: **Get MCP URL** in a machine's details gives its MCP server a public address with T3's own OAuth sign-in. On E2B, turn on **Public address** when creating the machine. Per-provider addresses and wake behavior are in [t3-protocol.md §10](t3-protocol.md#outside-mcp-clients).

## Templates and sign-in

**Settings → Templates** opens the same setup flow on each provider. Choose a source image, optional developer tools and any extra package names. Creating a setup machine starts billing. Use the checklist for GitHub, Claude, Codex and SSH, or open a terminal to customize the machine. Close the terminal and choose **Save template**. The private image includes its files and sign-ins. Anyone with access to that image may be able to use them.

**Portable template** saves the tool and package list directly, with no setup VM or storage charge. It can inherit another template’s declared packages. At launch, choose the destination account’s default image or enter a trusted local base image. The base image reference stays in that account.

A3Dock waits for the image, then removes the draft machine or suspends a retained checkpoint source. If cleanup is unconfirmed, retry from the draft. A setup machine with no open terminal is eligible for idle sleep after 30 minutes. **Discard draft** deletes the setup machine and its unsaved changes. Forgetting a saved template locally revokes its enrollment. Manage the underlying stored images and charges with the provider.

**Sync template across accounts** copies the declared tools and package list to the selected accounts. Each destination rebuilds them on its own base image at launch. Repeating sync updates that copy and leaves the destination’s default selection intact. Check package names against the destination distribution. Arbitrary terminal edits, browser login sessions and private keys stay with the original image.

**Sync credentials and keys** applies a saved profile or selected new values to account defaults, templates and explicitly selected machines. Choices include an Anthropic API key, OpenAI API key, GitHub token, Git name and email, SSH public access and per-machine SSH signing keys. A saved template can carry this enrollment when syncing its setup. The desktop stores each enrollment in Keychain, bound to the connection identity and image. Values are sent to the authenticated guest on launch. A live sync can wake an idle machine and restart T3 to load the new environment.

Choose trusted destinations. A3Dock does not collect browser cookies, local CLI sessions, private SSH keys or provider credentials for distribution. Signing keys are generated on the guest and reused during sync. Register the public key with your Git host if needed. Removing an enrollment prevents future provisioning. Revoke credentials at the issuer to invalidate copies already delivered.

## Work, previews and costs

- Select local T3 projects during creation or add them later. After T3 clones each repository, A3Dock checks out the selected local commit and branch. An incremental Git bundle carries unpublished commits up to 32 MiB over the authenticated transport. It never pushes to the origin. Commit working-tree changes first. The existing `.env` handoff is separate. Send projects only to machines you trust.
- Open machine details and choose **Find ports**. Ports open through a loopback URL after authentication. A3Dock filters its internal ports and supports HTTP and WebSockets. Closing the app ends the local routes.
- **Open terminal** opens a private login shell. **Terminal options** can attach to a named tmux session, run a command in a new shell, follow a service log or check the supervisor, T3, disk and memory. Each browser session gets a separate local origin and guest socket.
- **Sleep and spending** sets an idle timer from one minute to 24 hours. The default is three minutes. During a long usage reset, the optional rate-limit rule shortens the wait to 30 seconds if no agent is working. Keep the app running and your computer awake so it can wake machines for scheduled work.
- **Size and delete** queues a size change until work, approvals and open sessions permit it. A guest work profile adjusts build concurrency, CPU affinity and Node heap limits inside the available resources. A3Dock monitors the home filesystem, grows resizable home disks by 5 GB at a time above 80% usage up to 30 GB (small) or 60 GB (large), and warns about full or fixed disks. **Add disk space** grows a resizable home disk to a chosen size up to the same maximum, once the machine is idle. Large machines start with 20 GB, twice the small size's 10 GB. An independently billed data volume requires explicit growth from **Data disk**.
- A successful pause request alone never marks a machine asleep. A3Dock checks the provider's observed state. On an ignored pause it can retry twice after consecutive running observations. If sleep remains unconfirmed, assume billing continues. Check the provider dashboard and retry from the panel.
- Limits apply to the account or individual machine for the current UTC calendar month. The app blocks new starts at the account limit and wakes at either applicable limit. It asks idle, pausable machines to drain. It never forcibly terminates work to satisfy a local limit. The Sprites machine limit also goes to the provider.
- These safeguards cannot guarantee a final bill. Usage can arrive late, disk and snapshots may continue billing, and the app cannot observe activity while it is offline. Local estimates use the user's hourly rate and observed uptime. They exclude unobserved hours, storage, egress, tax and plan fees. Use provider-side limits for hard enforcement.

## Panel examples

These screenshots use local fixtures at the menu bar panel size.

| Template setup | Sync destinations |
| --- | --- |
| <img width="304" alt="Template setup and sign-in checklist" src="screenshots/template-dark.png"> | <img width="304" alt="Developer sync across several connected accounts" src="screenshots/sync-dark.png"> |
| **Port previews** | **Sleep and spending** |
| <img width="304" alt="Private preview ports in machine details" src="screenshots/previews-light.png"> | <img width="304" alt="Idle and monthly spending settings" src="screenshots/spending-dark.png"> |
