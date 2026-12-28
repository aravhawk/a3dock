# Cloud providers

Choose **Add provider** from the account menu or Settings. The picker shows what sleep keeps, how long a session can run and what can still cost money. Select a row for pricing, wake behavior and authentication. You can name several accounts on the same provider. Switching accounts leaves the other local proxies and their sleep checks running.

## Provider matrix

These are the features A3Dock uses. Each row links to its upstream contract. Plan limits and prices were checked against the public documentation on December 27, 2026. They can change. The quoted wake times describe provider behavior. Starting a new process, reconnecting T3 or restoring a large disk can add time.

| Provider | Connection and transport | Sleep, wake and continuous session | Template in A3Dock | Disk resize | What bills while asleep | Spend in the panel |
| --- | --- | --- | --- | --- | --- | --- |
| [Agent37](https://www.agent37.com/docs/agents-api/instances/sleep) | API key, private edge and SSH | Memory, about 1 s warm, no fixed cap | Existing base env and its private snapshot | Automatic growth and VM resizing | Disk and snapshot storage at $0.08/GB-month | Usage by VM and snapshot, wallet |
| [Boat](https://docs.boat.dev/openapi/boat-v1.yaml) | API key, commands and protected host | Disk, cold boot, trial 2 h, paid with no requested TTL | Saved snapshot by name | No | [Stopped disk retained at least 14 days](https://docs.boat.dev/pricing), saved images count toward plan quotas | Per-sandbox usage in dollars |
| [InstaBox](https://api.instabox.sh/v1/openapi.json) | API key or OAuth with PKCE, exec and private port | Memory via suspend, warm resume, [Free 2–8 h, paid configurable](https://instabox.sh/docs/machines/auto-pause) | Template ID or workspace snapshot | Online data disk growth on paid plans | [Snapshots free, extra disk $0.08/GiB-month](https://instabox.sh/docs/account/pricing) | Metered compute, disk, egress and GPU at list prices |
| [Daytona](https://www.daytona.io/docs/openapi.json) | API key, [Toolbox](https://www.daytona.io/docs/toolbox-openapi.json) and private preview | Linux VM pause, memory resume, workspace TTL | Linux VM snapshot without memory | No | [Storage allowance and rates apply](https://www.daytona.io/docs/en/billing/), no paused compute | Optional local estimate |
| [E2B](https://docs.e2b.dev/openapi-public.yaml) | API key, envd Connect and protected traffic | Memory, warm resume, Hobby 1 h, Pro 24 h. A3Dock requests 1 h with auto-pause | Template alias or disk snapshot | No | [Compute stops on pause](https://docs.e2b.dev/billing), check retention on compatible hosts | Optional local estimate |
| [Fly.io Sprites 2](https://docs.fly.io/sprites/api/2026-12-01/openapi.json) | API token, exec and private service | Idle suspend after 30 s without activity, memory when suspended, cold start after stop, no fixed cap | Checkpoint and fork, source retained | No | [Cold storage including suspend images $0.02/GiB-month](https://docs.fly.io/sprites/sprites-2/overview#pricing) | Metered list-price estimate and native monthly machine limit |
| [Blaxel](https://docs.blaxel.ai/api-reference/compute/create-sandbox) | API key and workspace, sandbox-api and port proxy | [Standby after about 15 s without connections, under 25 ms warm resume](https://docs.blaxel.ai/knowledge-base/configuration-and-operation/understanding-sandbox-active-vs-standby-states-and-billing), workspace lifecycle | [Snapshot fork](https://docs.blaxel.ai/Sandboxes/Fork) or image with sandbox-api | No | Snapshots and volumes | Optional local estimate |
| [Modal](https://modal.com/docs/guide/sandboxes) | Token ID and secret, official Modal SDK, TLS tunnel, optional GPU | No resume in A3Dock, ephemeral session up to 24 h | [Filesystem image](https://modal.com/docs/guide/sandbox-snapshots) or registry image | No | Running sandbox and GPU bill until termination, images can outlive it | Optional local estimate |
| [Vercel Sandbox](https://vercel.com/docs/sandbox/concepts/persistent-sandboxes) | Access token and project ID, session commands and port route | Disk, new session, Hobby 45 min, paid 24 h. A3Dock requests 45 min | Persistent sandbox and snapshot ID | No | [Snapshot storage $0.08/GB-month on paid plans](https://vercel.com/docs/sandbox/pricing), Hobby quota applies | Optional local estimate |
| [Custom SSH / Hetzner VPS](https://docs.hetzner.com/cloud/billing/faq/) | Trusted OpenSSH host alias, local forwarding | No cloud power control, host dependent | Bring a dedicated existing server | Managed by its owner | VPS charges continue until the owner deletes it | Optional local estimate |

All ten adapters support command execution and local port previews. Disk resize refers to changes A3Dock makes itself. Provider-side controls, supported machine sizes, API scopes, egress costs and team discounts vary. Some providers auto-suspend independently of the desktop. An open WebSocket, terminal or preview can keep a machine active. A session limit can also interrupt work even with **Stay awake** selected.

## Connection notes

- **Agent37** keeps its original API key in Keychain, the local state directory, machine pairing, SSH registration and saved base env. Adding another Agent37 account gives it a separate namespace.
- **Boat** uses the v1 HTTPS API. The original CLI flow in [the t3boat history](https://github.com/aravhawk/a3dock/blob/5a6d2c0/apps/desktop/src-tauri/src/boat.rs) requested no auto-stop and retried only the trial limit. The adapter preserves that rule, requests disk retention and recognizes a completed archive as stopped. Save important changes before the retention window ends.
- **InstaBox** uses workspace machines with private ports. Personal-only machines cannot use OAuth or snapshots. Only save sign-ins on a workspace you trust. The API accepts a workspace API key or a [public desktop OAuth client](https://instabox.sh/docs/security/oauth-apps). Use a registered `ibapp_` client ID, or configure `INSTABOX_OAUTH_CLIENT_ID`. Register the loopback callback `http://127.0.0.1/callback` with dynamic ports. Allow `machines:read`, `machines:write`, `machines:delete`, `images:read` and `images:write`. The browser grants access with PKCE. A3Dock verifies the issuer and state and rotates the grant in Keychain. For [Org Secrets](https://instabox.sh/blog/secrets), select secret names when launching a machine. The provider manages their values.
- **Daytona** uses [Linux VM snapshots](https://www.daytona.io/docs/en/sandboxes/) that support pause. A container-only image cannot provide VM memory resume.
- **E2B compatible** accepts an HTTPS API origin tied to its own profile. For [Minitap Machines](https://www.minitap.ai/docs/machines/guides/migrate-from-e2b), enter `https://api.machines.minitap.ai` and a Minitap key. Use a named template built on that host. Paused storage is billed and paused machines expire after 30 days. Other compatible deployments must implement the same list, connect, pause, authenticated envd and protected traffic APIs. A3Dock enables its snapshot builder only on the verified E2B endpoint.
- **Sprites** requires Sprites 2 with the `2026-12-01` API. A saved checkpoint belongs to its source Sprite. Deleting the source in the provider dashboard can invalidate the template.
- **Blaxel** requires a workspace name and a sandbox image that runs [sandbox-api](https://docs.blaxel.ai/Sandboxes/Processes). A bare base image cannot serve exec and port requests.
- **Modal** uses the bundled `modal@0.12.1` SDK helper. It runs on demand. No extra login or Python install is needed. Save a filesystem image and push your work before the session ends. Termination destroys the running filesystem.
- **Vercel** uses a persistent, named sandbox in the selected project. Sleep ends its current session. The next explicit wake starts a new session from disk. Process memory and pending approvals cannot survive that transition.
- **SSH** uses your existing SSH configuration. Pick a known host with strict host key checking, non-interactive authentication and root or passwordless sudo. Use a dedicated Linux machine with no existing T3 installation. Provisioning installs software as root. Detaching closes the app's tunnel and removes the local pairing. It leaves the server, software and files in place.

The portable guest needs Bash, root access, Linux x86-64 or ARM64, outbound access for package downloads, and a provider that permits background processes and WebSockets. Debian or Ubuntu images are preferred. The installer also handles RPM images with dnf. Bring your own compatible image where the default lacks the required guest features. A private route must reach the gateway on port 3777. Keep other service ports private.

## Templates and sign-in

A setup VM is billable. Open **Templates → Create and open terminal**. Install your tools or sign in there, close the terminal tab and save. Each image stays with its provider and account. Start another template from a saved image to customize it without changing the original. Agent37 retains its **Base env** workflow.

Saving waits for the image, then cleans up the setup VM or suspends a retained checkpoint source. An unconfirmed cleanup stays visible. On paid InstaBox plans you can grow the data disk online under **Machine details → Data disk**. A request never shrinks a disk or triggers a reboot. Setup VMs with pause support are eligible for idle sleep after 30 minutes with no open terminal. **Discard draft** deletes the setup VM and unsaved changes. Manage retained snapshots in the provider dashboard. Treat templates containing sign-ins as private data.

**Settings → Sync credentials and keys** applies the chosen settings to the selected account and template references in one operation. It supports an explicitly supplied Anthropic API key, OpenAI API key, GitHub token, Git name and email, an SSH public key and a new per-machine signing key. Only choose trusted images. A guest with these settings can use the supplied credentials.

The desktop keeps each selection in Keychain and provisions it when launching a new machine through the authenticated guest channel. Existing machines and template images stay unchanged. The app never reads browser sessions, local CLI login caches or private SSH keys for distribution. Provider tool acceptance, token scopes and registering a newly generated signing public key with GitHub may still require user action. Removing a selection prevents future provisioning. Revoke a key at its issuer to invalidate existing copies.

## Work, previews and costs

- Select local T3 projects during creation or add them later. After T3 clones each repository, A3Dock checks out the selected local commit and branch. An incremental Git bundle carries unpublished commits up to 32 MiB over the authenticated transport. It never pushes to the origin. Commit working-tree changes first. The existing `.env` handoff is separate. Send projects only to machines you trust.
- Open machine details and choose **Find ports**. Ports open through a loopback URL after authentication. A3Dock filters its internal ports and supports HTTP and WebSockets. Closing the app ends the local routes.
- **Sleep and spending** sets an idle timer from 1 minute to 24 hours. The default is 3 minutes. When T3 reports a long usage reset, the optional rate-limit rule shortens the idle wait to 30 seconds if no agent is working. Automatic scheduled wakes through the guest are specific to Agent37.
- A successful pause request alone never marks a machine asleep. A3Dock checks the provider's observed state. On an ignored pause it can retry twice after consecutive running observations. If sleep remains unconfirmed, assume billing continues. Check the provider dashboard and retry from the panel.
- Limits apply to the account or individual machine for the current UTC calendar month. The app blocks new starts at the account limit and wakes at either applicable limit. It asks idle, pausable machines to drain. It never forcibly terminates work to satisfy a local limit. The Sprites machine limit also goes to the provider.
- These safeguards cannot guarantee a final bill. Usage can arrive late, disk and snapshots may continue billing, and the app cannot observe activity while it is offline. Local estimates use the user's hourly rate and observed uptime. They exclude unobserved hours, storage, egress, tax and plan fees. Use provider-side limits for hard enforcement.

## Panel examples

The screenshots below use local browser fixtures at the menu bar panel size. They illustrate states without connecting to a billable account.

| Setup VM | Sync destinations |
| --- | --- |
| <img width="304" alt="Paused template with terminal and save actions" src="screenshots/template-dark.png"> | <img width="304" alt="Four selected defaults and template destinations" src="screenshots/sync-dark.png"> |
| **Port previews** | **Sleep and spending** |
| <img width="304" alt="Private preview ports found on a busy machine" src="screenshots/previews-light.png"> | <img width="304" alt="Idle, account and machine limits" src="screenshots/spending-dark.png"> |
