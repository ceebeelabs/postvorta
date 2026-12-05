# AGENTS.md

Guidance for coding agents working in this repository. CLAUDE.md points here.

- **What this is:** a deep-sky imaging session controller for the Mac. Read
  [README.md](README.md), then [docs/charter.md](docs/charter.md).
- **Phase:** research. The documents in `docs/` come before any code.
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
