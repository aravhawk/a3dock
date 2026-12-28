# Live tests on Agent37 VMs

Bash + curl + jq scripts that do what the Rust app will do on Agent37, against the real API, and
check the VM side (`src/machine/{provision.sh,boot.sh,watchdog.mjs,tools.sh}`). The contract they
exercise is `docs/vm-protocol.md`. They cost real credit (a few cents for the whole set).

The workspace key is read from `~/.config/a3dock-dev/agent37_key` (`A37_KEY_FILE`) into a variable,
sent on curl's stdin, never printed; responses are scrubbed of `sk_live_…`. Instances are named
`a3dock-dev-p2-…` (`PREFIX`) with metadata `{app: "a3dock-dev"}`; ids, secrets and logs go to `.state/`.

| Script | Checks |
| - | - |
| `01-provision.sh NAME [VERSION]` | create (`TEMPLATE=` for a base env), keepalive port, provision; T3 and watchdog through the edge, the keepalive URL serves only `GET /keepalive` |
| `02-sleep-wake.sh NAME [laptop]` | drain + ack → drained → auto-sleep (or `/sleep-check` + the sleep API), wake, `/activity`; T3 keeps its pid |
| `03-cold-boot.sh NAME` | restart, resize up and down: T3 and the watchdog back via the entrypoint; keep-awake voided |
| `04-cron.sh NAME` | a due time (test hook) → wake cron → sleep → the cron wakes the VM → watchdog holds it up. Needs a VM from a template |
| `05-base-env.sh NAME` | tools install, status, sign-ins up to their pages, callback relay; `SNAPSHOT=<template>` saves it |
| `06-upgrade.sh NAME FROM TO` | same-version, live (new scripts) and new-version provisions: who restarts |
| `07-keep-awake.sh NAME` | keep-awake holds the VM past the idle timeout with only the pings |
| `08-idle-sleep.sh NAME` | nobody around: idle → drain → no ack → auto-sleep |
| `99-cleanup.sh` | deletes what these made, checks none is left |

A full run: `05-base-env.sh base` with `SNAPSHOT=a3dock-dev-p2-base`; `01-provision.sh m1`;
`TEMPLATE=a3dock-dev-p2-base 01-provision.sh m2`; `01-provision.sh m3 0.1.16`; then `02` on m1 and
m3 (`laptop`), `04` on m2, `06 m3 0.1.16 0.1.17`, `03` on m3, `07` and `08` on m1; `99-cleanup.sh`.
