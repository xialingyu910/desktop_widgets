# app (module tier)

Internal vocabulary of the `crates/app` composition root. Refines, never redefines, the root `GLOSSARY.md`.

## Language

**Instance Wakeup**:
The request a second launch sends to the already-running instance to reveal and briefly highlight the **Compact View**, after which the second launch exits; it never changes **Click-Through** or position locking.
_Avoid_: Activation, focus request, single-instance ping

**Resume Warmup**:
The two-step sampling burst after a power pause ends: a baseline **Metric Snapshot** published immediately (differential metrics shown as `—`), then a real one `250 ms` later, from which the regular refresh cadence restarts.
_Avoid_: Resume sample, warm start, catch-up poll

**Device Change Debounce**:
The trailing `2s` quiet window that collapses a burst of device-topology notifications into one full **Hardware Inventory** rescan plus one metrics device re-enumeration; every new notification restarts the window, and notifications during a power pause wait until **Resume Warmup** completes.
_Avoid_: Device refresh throttle, hotplug delay
