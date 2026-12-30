# Cargo Workspace Star-DAG Partition and Latest-Value Threading Model

For v1 of Desktop Widgets, we will organize the codebase as a Cargo workspace with five deep library crates (`contracts`, `metrics`, `inventory`, `config`, `desktop_ui`) wired by a single `app` binary composition root (`crates/app/`). All domain modules depend exclusively on the zero-OS-dependency `contracts` crate, forming a strict two-layer star DAG with no lateral dependencies between sibling modules. Win32 windowing, tray hosting, and Direct2D/DirectWrite/DirectComposition rendering stay unified inside `desktop_ui`, while `app` owns background worker threads, latest-value overwrite slots, and `PostMessageW` UI wakeups using standard-library threads without an async runtime.

## Considered Options

- **Single binary crate (`src/<module>/`)**: Fewer `Cargo.toml` files, but module isolation and acyclic dependencies rely on review discipline rather than compiler enforcement, and `windows` crate types easily leak into pure logic.
- **Splitting `windowing` and `ui` into separate modules**: Separating Win32 `HWND` lifecycle from Direct2D/DirectComposition rendering creates a chatty seam across `IDCompositionTarget` binding, Per-Monitor DPI layout sync, hit-testing for drag vs. "详细 ↗" clicks, **Click-Through** control, and **Detail View** teardown (which must destroy `HWND` and D2D resources together).
- **Async runtime (`tokio`) with streaming `mpsc` snapshot queues**: Adds unnecessary binary size and resident memory overhead for a 1 Hz desktop widget, and streaming queues risk backlog accumulation or redundant repaints across sleep/resume bursts.

## Consequences

- `metrics`, `inventory`, `config`, and `desktop_ui` can be built and black-box verified in parallel against `C-01@v1`–`C-05@v1` after a single `seam-skeleton` lands `crates/contracts` and module stubs, then assembled in `crates/app/` during the closing `composition` slice.
- `metrics` and `inventory` expose synchronous, `HWND`-free interfaces, making channel backoff, OEM placeholder sanitization, and timeout handling straightforward to unit-test without a live desktop session; `desktop_ui` keeps pure layout, snapping, and formatting sub-modules testable without `HWND`s.
- Latest-value overwrite slots paired with coalesced `PostMessageW` notifications guarantee zero idle wakeups and natural backpressure, while release LTO still produces a single self-contained `.exe`.
