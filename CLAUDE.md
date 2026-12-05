# CLAUDE.md

For runtime boundaries, regression contracts and workspace commands, read the [project rules](AGENTS.md).

## Agent skills

Clarify domain language and decisions first. For multi-session changes, record the spec and its dependent tickets in the tracker, implement unblocked tickets against their acceptance criteria, then review the change against the spec. Triage incoming reports before scheduling them.

### Issue tracker

Track specs, defects, and implementation tickets in imal1/MioBridge. See the [GitHub Issues conventions](docs/agents/issue-tracker.md).

### Triage labels

When triaging an issue, use the [five project labels](docs/agents/triage-labels.md).

### Domain docs

Use the shared glossary when naming domain concepts and consult relevant ADRs before changing behavior. See the [domain documentation conventions](docs/agents/domain.md).

## Code navigation

When the configured code-review graph is available, start code exploration with semantic search or a caller query. For a review, use change detection and impact analysis before reading the affected files. Follow the existing workflows for [exploration](.claude/skills/explore-codebase/skill.md), [diagnosis](.claude/skills/debug-issue/skill.md), [refactoring](.claude/skills/refactor-safely/skill.md), or [review](.claude/skills/review-changes/skill.md). Read source directly when the graph has insufficient coverage.
