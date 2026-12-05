Implementation of one piece of #{{issue}} in {{repo}}, from an owner-approved design or document.

READ FIRST: the issue, the document and ADRs it links and the owner's decisions on it, docs/charter.md "The rules", CONTRIBUTING.md and AGENTS.md.

{{prompt}}

HARD RULES
- Motion and frame safety (standing rules 5 and 6): a path that can command the mount has a test for the case it allows and one for the unknown-state case it must refuse; a change to the frame commit has a test that stops the core on each side of the commit.
- No guessing (standing rule 3): if the issue leaves something undecided, stop and ask in your result instead of choosing.
- Tests first where there is behavior: a test that fails on `main` and passes with your change. Tests run offline against the fakes, each on a free port.
- Existing behavior stays identical unless the issue changes it; pin it in tests before changing anything.
- Committing a document or ADR from an accepted research report: commit it as the owner accepted it, plus the owner's decisions, and nothing else.
- One PR for your piece, "Part of #{{issue}}" (or "Fixes #{{issue}}" if your prompt says it is the last piece). Description per the template, with a table of what is done and what is deliberately not, and what was not checked on hardware.
