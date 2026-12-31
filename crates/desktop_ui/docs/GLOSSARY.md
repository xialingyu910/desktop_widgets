# desktop_ui (module tier)

Internal vocabulary of `crates/desktop_ui`. Refines, never redefines, the root `GLOSSARY.md`.

## Language

**Fallback Placement**:
The temporary position of the **Compact View** at the primary monitor's top-right work-area corner (`16 DIP` inset), used while the monitor named by the saved **Display Anchor** is absent; it is never persisted and never replaces the saved **Display Anchor**.
_Avoid_: Default position, reset position, recovery rect

**Render Pause**:
The combined state that is active while the session is locked, the system is suspended, or the console display is off; the **Compact View** stops repainting and the host reports only its transitions.
_Avoid_: Sleep mode, idle state, power state

**Click-Through Suspension**:
A temporary, unpersisted override that disables **Click-Through** while no system tray icon exists, so the user is never left without a way to interact with the **Compact View**; it ends when the tray icon returns.
_Avoid_: Click-Through reset, safe mode

**Detail Category**:
One of the seven fixed navigation pages of the **Detail View** (CPU, 内存, GPU, 主板与 BIOS, 存储与卷, 网络, 系统), each presenting one slice of the **Hardware Inventory**; CPU is selected whenever the **Detail View** opens.
_Avoid_: Tab, section, page

**Displayed Inventory**:
The **Hardware Inventory** the **Detail View** is currently presenting; it is kept while a refresh is loading or after it fails, so it may be older than the latest inventory state, and it is what makes copying and the stale-data badge possible.
_Avoid_: Current inventory, cached data, last state
