## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues (`xialingyu910/desktop_widgets`) via `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the five default canonical triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`/GLOSSARY.md`, `/docs/adr/`, plus lazy module-tier docs). See `docs/agents/domain.md`.

### Checks & standards

Run `powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1` (mirrors `.github/workflows/ci.yml`) before committing; see `CODING_STANDARDS.md` during review.
