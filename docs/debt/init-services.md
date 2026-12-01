# Debt: init and services (`bzinit`)

`bzinit` is PID 1: `userspace/system/bzinit/src/main.rs` reads the service files in `/system/config/services/`, `supervisor.rs` spawns, reaps and restarts services, and `control.rs` serves the control socket that `bzctl` (`userspace/system/bzctl`) uses.
Missing services (`bzlogd`, `bztimed`, `bztty`, health checks) are not debt: they are roadmap M11 (bz-dj0).
What counts as debt, and how to add an item: [README](README.md).

No open items.
