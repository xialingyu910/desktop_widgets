# Display Anchor Resolution Semantics

`C-05@v1` fixes the shape of **Display Anchor** but not its meaning, and `desktop_ui` is its only interpreter. We define it as follows. `monitor_device_path` is the stable `DISPLAYCONFIG_TARGET_DEVICE_NAME.monitorDevicePath` from `QueryDisplayConfig`. `offset_x_dip`/`offset_y_dip` measure the distance from the window edges to the work-area edges named by `anchor`; for `EdgeAnchor::None` they are measured from the work-area top-left. A missing monitor yields a **Fallback Placement** that is never written back. A user drag while in **Fallback Placement** expresses new intent and replaces the saved anchor. We chose this because persisted configs outlive the code: once anchors are written, changing their interpretation would silently move every user's widget.

## Considered Options

- **GDI device name (`\\.\DISPLAY1`) as monitor identity**: available directly from `MONITORINFOEXW`, but it can be renumbered across reboots, docking and driver updates, so the widget would jump to the wrong monitor.
- **Offsets always from work-area top-left**: simpler, but a widget snapped to the right or bottom edge would drift away from that edge when resolution, scaling or taskbar size changes.
- **Never overwriting the saved anchor while in Fallback Placement, even after a drag**: protects the external layout, but drops the user's deliberate choice and puts the widget back somewhere they moved it away from when the monitor reconnects.
