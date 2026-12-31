# config (module tier)

Internal vocabulary of `crates/config`. Refines, never redefines, the root `GLOSSARY.md`.

## Language

**Storage Location**:
The process-wide resolved place where `config.toml` and `logs\` live, combining a `StorageMode`, a directory (the executable directory in **Portable Mode**, otherwise `%APPDATA%\DesktopWidgets\`) and whether that directory is writable.
_Avoid_: Config dir, data path, app folder

**Config Env**:
The injected view of the outside world that the config core depends on: the current executable path, the Roaming AppData directory and the registry.
_Avoid_: Platform, OS layer, context
