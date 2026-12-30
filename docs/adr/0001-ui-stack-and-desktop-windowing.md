# Native Win32/Direct2D UI Stack and Rainmeter-Style Desktop Windowing

For v1 of Desktop Widgets, we will build the UI and window host directly on `windows-rs` + Win32 + Direct2D / DirectWrite / DirectComposition with lightweight in-house stack/row layout and native `Shell_NotifyIconW` / `TrackPopupMenuEx` tray integration, rather than adopting a higher-level Rust GUI framework or WebView. Desktop pinning for **Compact View** will use an independent top-level `WS_POPUP` window (without `WS_MINIMIZEBOX`, with `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`), bottom-pinned via `WM_WINDOWPOSCHANGING` and kept visible across `Win+D` via `EVENT_SYSTEM_FOREGROUND` + an invisible helper anchor window (supporting both Win10/Win11 <24H2 `WorkerW` and Win11 24H2+ `Progman`), instead of cross-process `SetParent`. Visual backgrounds will use self-drawn premultiplied-alpha translucent rounded cards on DirectComposition rather than Windows 11 system `DWMWA_SYSTEMBACKDROP_TYPE` (Mica/Acrylic).

## Considered Options

- **Slint (`winit` + `renderer-software`)**: Lowest footprint among GUI frameworks, but software rendering bypasses DirectWrite (weaker Windows CJK hinting) and carries Royalty-free attribution or GPLv3 licensing constraints.
- **iced (`tiny-skia`) / egui / GPUI / Tauri (WebView2)**: Either exceed our resident memory budget (30–350+ MB vs. ~3–15 MB target), bloat single-exe size, or suffer Windows transparent-window and multi-process overhead.
- **Cross-process `SetParent` to `WorkerW`/`Progman` or `GWLP_HWNDPARENT` owner**: Implicitly triggers `AttachThreadInput` (risking Shell input deadlocks), breaks Per-Monitor DPI Awareness V2 across mismatched HWND trees, fails on Win11 24H2 `Progman` restructuring, and destroys the widget window when `explorer.exe` restarts.
- **Win11 `DWMWA_SYSTEMBACKDROP_TYPE` (Mica/Acrylic)**: Unavailable on Windows 10 and automatically falls back to an opaque solid color whenever the window is inactive—which is ~99% of the time for a desktop widget.

## Consequences

- Resident footprint stays minimal (~3–15 MB RAM, ~1.5–3 MB single executable, zero external runtime) with crisp native DirectWrite CJK rendering, Per-Monitor DPI V2 support, and full `HWND` lifecycle control across `explorer.exe` restarts.
- All configuration in v1 is delivered through native Win32 context menus (shared between the tray icon and **Compact View**), avoiding a separate settings window; visual opacity uses discrete menu presets (`100% / 85% / 70% / 50% / 30%`) instead of a continuous slider.
- UI layout and controls are maintained in-house without a widget toolkit; if future versions add complex multi-page forms, a separate on-demand settings surface can be evaluated later without burdening the always-on **Compact View** process.
