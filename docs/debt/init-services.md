# Debt: init and services (`bzinit`)

`bzinit` is PID 1: `userspace/system/bzinit/src/main.rs` reads the service files in `/system/config/services/`, and `supervisor.rs` spawns, reaps and restarts services. `bzctl` (`userspace/system/bzctl`) reports their state.
Missing services and commands (`bzlogd`, `bztimed`, `bztty`, health checks, `bzctl stop` and `logs`) are not debt: they are roadmap M11 (bz-dj0, bz-ryy).
What counts as debt, and how to add an item: [README](README.md).

### `restart = "always"` restarts without delay or limit

- Where: `userspace/system/bzinit/src/supervisor.rs`, the `RestartStrategy::Always` branch.
- Limitation: the service is respawned at once, every time.
- Impact: a service that dies at start loops forever and floods the log and the CPU.
- Fix: apply the same backoff and retry limit as `ExponentialBackoff` (without blocking, see below).
- Issue: bz-ryy.

### Backoff sleeps inside PID 1

- Where: `userspace/system/bzinit/src/supervisor.rs`, the `RestartStrategy::ExponentialBackoff` branch (`Thread::sleep(Duration::secs(backoff_seconds))`, up to 64 s).
- Limitation: `bzinit` sleeps in its main loop before respawning.
- Impact: while it sleeps, PID 1 reaps no zombies, restarts no other service and answers no `bzctl` request.
- Fix: record a restart deadline per service and let the main loop respawn when it passes (a timed wait instead of a sleep).
- Issue: none yet (could join bz-ryy).
