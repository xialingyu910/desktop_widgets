# Detail View Shares GPU Devices with Compact View

The **Detail View** must free "all associated D2D/DWrite/DComp resources" when it closes, but it does not create its own GPU device stack. The D2D/DWrite factories and the D3D11, D2D and DirectComposition devices are created once, owned by the host (moved out of the **Compact View**'s `DCompRenderer`) and shared by both views. The **Detail View** creates only per-window resources: swap chain, `IDCompositionTarget` and visual, D2D device context, brushes, text formats and text layouts. All of these are dropped together with its `HWND` on close. We chose this because a second D3D device costs several MB on every open and would put the ≤ 25 MB post-close Private Working Set budget at risk. So "associated resources" means everything created *for this window*, not the shared devices that keep living for the **Compact View**.

## Considered Options

- **Separate device stack per Detail View window**: simplest ownership, and closing really does release every GPU object. But each open pays for a fresh D3D11/D2D/DComp device, and two independent devices need two device-loss recovery paths.

## Consequences

- Device loss goes through one recovery path that rebuilds both views' resources and counts failures in one `DeviceRecoveryTracker`. Three consecutive failures return `UiError::DeviceLostExhausted` whichever window detected the loss.
- The leak check for repeated opening and closing compares GDI/USER handle counts and private bytes after the first open, because the shared devices stay alive by design.
