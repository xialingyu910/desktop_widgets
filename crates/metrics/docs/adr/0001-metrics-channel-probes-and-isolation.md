# Per-Channel PDH Isolation, DXGI/NVML Probe Strategy, and `test-support` Seam

Inside `crates/metrics`, each PDH-backed **Metric Snapshot** channel (CPU, Disk, GPU) owns an independent `PDH_HQUERY` handle and retry/backoff state machine (`1 immediate retry -> 2s -> 5s -> 15s -> 60s`), while CPU falls back to `GetSystemTimes` and `CallNtPowerInformation` during PDH backoff. Cross-vendor GPU utilization and dedicated VRAM use DXGI enumeration (classifying discrete GPUs via PnP PCI `Bus > 0` or NVIDIA vendor ID, falling back to `DedicatedVideoMemory >= 1 GiB`) paired with PDH `GPU Engine` / `GPU Adapter Memory`, and NVIDIA temperature uses a thin `LoadLibraryW("nvml.dll")` FFI adapter behind an internal `GpuThermalProbe` trait, bound by PCI BDF (`0000:BB:DD.F`) and conservatively gated on `CfgMgr32` `D0` power state (any power-query failure is treated as non-`D0` to avoid waking a sleeping dGPU). To keep `MetricsSampler` non-generic and its default public surface identical to `C-01@v1`, OS probe injection (`MetricsSampler::with_probes` and internal probe traits) is exposed only behind an opt-in `test-support` Cargo feature for black-box integration tests.

## Considered Options

- **Shared `PDH_HQUERY` across CPU, Disk, and GPU**: Simpler handle management, but a missing or permission-restricted GPU counter can disrupt CPU and Disk collection or force full-query rebuilds across healthy channels.
- **`D3DKMTQueryStatistics` for GPU usage/VRAM and `nvml-wrapper` for temperature**: `D3DKMTQueryStatistics` relies on semi-documented WDDM DDI layouts that vary across Windows builds, and `nvml-wrapper` adds an external dependency where thin `LoadLibraryW`/`GetProcAddress` FFI gives exact control over one-shot session probing and symbol validation.
- **`pub(crate)`-only probe injection or extending `C-01@v1`**: Keeping `with_probes` `pub(crate)` prevents external black-box acceptance tests under `crates/metrics/tests/` from injecting probe doubles, while adding probe traits to `C-01@v1` leaks internal OS seam details into the `app` composition root contract.

## Consequences

- Channel faults, access-denied errors (`PermissionRestricted`), and PDH backoff are strictly isolated per channel; `reset_baseline()` and `refresh_devices()` clear backoff timers so wake-from-sleep and device hotplug recover immediately without waiting up to 60 seconds.
- Persisted `MetricsSelection` identifiers remain stable across reboots: `GpuDescriptor.id` uses normalized PnP Device Instance ID (falling back to PCI IDs + ordinal) and `NicDescriptor.id` uses `MIB_IF_ROW2.InterfaceGuid`, while `GetIfTable2` filters out loopback, non-hardware, and NDIS `FilterInterface` adapters to avoid double-counting.
- External black-box tests in `crates/metrics/tests/` run with `--features test-support` against the exact `C-01@v1` methods, while production builds omit `test-support` and compile only the `C-01@v1` surface.
