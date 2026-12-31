# App-Owned Instance Wakeup Listener, Exit-in-Panic-Hook, and Two Extra Worker Threads

`C-04@v1` gives `app` no hook for custom window messages, so **Instance Wakeup** is received by an `app`-owned `HWND_MESSAGE` listener window on its own small thread (`RegisterWindowMessageW` + `ChangeWindowMessageFilterEx(MSGFLT_ALLOW)`), which forwards to `UiWakeupHandle::reveal_compact_view()`; a second launch finds it with `FindWindowExW(HWND_MESSAGE, ...)`. Panics keep the default `unwind` strategy and the global panic hook itself ends the process with `std::process::exit(101)` after redacted logging and `cleanup_tray_best_effort()`, so a panic on any thread terminates the whole process. Beyond ADR-0002's UI, metrics and inventory threads, `app` also runs this listener thread and a settings thread that performs `config::save` (latest pending config only) and `sync_autostart` off the UI thread.

## Considered Options

- **Listener window created on the UI thread inside `on_ready`**: saves a thread, but relies on `desktop_ui` dispatching foreign windows through `GetMessageW(None, ...)`, which `C-04@v1` does not promise.
- **Interface change request on `C-04` so `desktop_ui` handles the wakeup message**: cleaner ownership of all windows in one module, but reopens a shipped contract for a concern `app` can satisfy alone.
- **`HWND_BROADCAST` of the registered message**: wakes every top-level window in the session and still needs a receiving window with the UIPI filter applied.
- **`panic = "abort"` in release**: smaller binary, but `abort` on Windows raises a WER crash dialog, violating the no-dialog requirement.
- **Config saves and registry writes on the UI thread or the inventory thread**: the UI thread can stall on slow **Portable Mode** media; the inventory thread can be blocked up to 5 s by a scan.

## Consequences

- A second launch that cannot find the listener within ~1 s (first instance still starting or hung) gives up and still exits with code `0`; a request that arrives before `on_ready` is held and replayed once the handle exists.
- Shutdown never joins the inventory thread (a hung WMI call cannot be cancelled); it waits at most 1 s for the settings thread to flush, calls `request_exit()`, then `process::exit` once the message loop returns.
