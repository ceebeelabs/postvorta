# AGENTS.md

Guidance for coding agents working in this repository. CLAUDE.md points here.

- **What this is:** a deep-sky imaging session controller for the Mac. Read
  [README.md](README.md), then [docs/charter.md](docs/charter.md).
- **Status:** pre-alpha; nothing works end to end yet. The research documents
  are in [docs/](docs/), the decision records in
  [docs/adr/](docs/adr/README.md), and the build follows the charter's
  [milestones](docs/charter.md#milestones).
- **Code follows the documents and ADRs.** A change that contradicts one
  changes the document or ADR in the same pull request, or stops and asks. An
  accepted ADR is not rewritten: a new ADR replaces it
  ([docs/adr/README.md](docs/adr/README.md), "Format").
- **The rules that matter most:** never move the mount from an unknown state;
  frames on disk are the truth; stop instead of guessing. The full list is in
  the charter, "The rules".
- **Hardware:** you cannot reach a mount or a camera. A fake or a simulator
  shows that the code and its assumptions agree, never how real hardware
  behaves. Say what was not checked on hardware.
- **Rules for every change:** [.daedalus/standing-rules.md](.daedalus/standing-rules.md).
- **How changes are reviewed:** [CONTRIBUTING.md](CONTRIBUTING.md), "Reviewing".
- **Decisions:** [docs/adr/](docs/adr/README.md).
- Read the sections of documents your task points to, not whole documents.
