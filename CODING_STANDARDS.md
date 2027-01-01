# Coding Standards

Judgement-call conventions for review across this repository. Mechanical checks (`rustfmt`, `clippy`, workspace lints in `Cargo.toml`) live in `.github/workflows/ci.yml` and `scripts/check.ps1` and are omitted here.

## Win32 FFI and `unsafe`

- Document every new or edited `unsafe` block with a `// SAFETY:` comment stating the upheld invariant, because Win32 pointer lifetimes and out-parameters are not checked by the compiler.
- Wrap owned Win32 handles (`HANDLE`, `HWND`, `HGLOBAL`, `HKEY`, clipboard locks) in dedicated RAII newtypes rather than passing raw `usize` or bare handles across functions, because early returns and error paths otherwise leak OS resources.

## Integration Tests

- Extract shared test doubles, scripted hosts, and manual clocks into `<crate>/tests/common/mod.rs` once a harness is reused across three or more integration test files, because copy-pasted harnesses turn every port-trait change into shotgun surgery.
- Mark tests that require a live interactive Windows desktop session or spawn the real GUI binary with `#[ignore = "requires interactive Windows desktop session"]`, so `cargo test --workspace` stays fast and headless-safe in CI.

## PowerShell 5.1 Scripts

- Declare `#Requires -Version 5.1` and avoid PowerShell 7+ syntax, because Windows ships 5.1 by default.
- Wrap native tool invocations (such as `cargo`) with `$ErrorActionPreference = "Continue"` and an explicit `$LASTEXITCODE -ne 0` check, because Windows PowerShell 5.1 aborts on redirected native stderr (`2>&1`) under `$ErrorActionPreference = "Stop"`.
- Resolve relative `CARGO_TARGET_DIR` paths against the repository root before leaving it, because callers may invoke scripts from subdirectories.
