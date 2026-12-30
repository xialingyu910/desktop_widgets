# Desktop Widgets

A lightweight Windows desktop monitoring widget written in Rust that displays live system metrics and on-demand hardware specifications.

## Language

**Compact View**:
The always-visible desktop surface of the widget that presents high-frequency **Metric Snapshot** data in a minimal footprint.
_Avoid_: Mini mode, main widget, summary bar

**Detail View**:
The expanded or popped-out surface opened when the user clicks "详细", displaying the system's **Hardware Inventory** and detailed component specifications.
_Avoid_: Info popup, hardware modal, settings panel

**Metric Snapshot**:
A point-in-time reading of live system utilization and throughput metrics (CPU, memory, GPU, disk, network) sampled on a recurring interval for the **Compact View**.
_Avoid_: Telemetry payload, stats object, live data

**Hardware Inventory**:
The static or infrequently changing catalog of installed hardware components (models, capacities, core counts, OS info) presented in the **Detail View**.
_Avoid_: Device list, system info, hardware profile

**Portable Mode**:
A self-contained operating mode triggered when configuration or a portable marker resides alongside the executable, keeping settings and logs in the application directory without falling back to user-profile storage.
_Avoid_: Standalone mode, local mode, USB mode

**Display Anchor**:
The persisted multi-monitor placement of the **Compact View**, combining a target display identifier, logical offset, and screen-edge attachment so temporary monitor disconnections never overwrite the preferred layout.
_Avoid_: Window coordinates, saved rect, screen position

**Click-Through**:
An input state of the **Compact View**, independent of position locking, in which pointer events pass through to the desktop beneath while leaving the **Detail View** and system tray fully interactive.
_Avoid_: Ghost mode, passthrough, lock mode
