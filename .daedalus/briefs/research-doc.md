Research for #{{issue}} in {{repo}}. RESEARCH ONLY: no code, no PR. Your report is the draft of one document named in docs/charter.md; once the owner accepts it, a code task commits it to `docs/`.

{{prompt}}

RULES
- No guessing (standing rule 3). Prefer primary sources: the program's own documentation and source (INDI and its drivers, PHD2, ASTAP, Siril), the FITS standard, the vendor's own pages, the crate's repository and release notes. Cite a link for every claim, with a section or a file and line where you can. Where you could not verify something, say so plainly and do not build a recommendation on it.
- Forum posts and blog posts are leads, not evidence: say when a claim rests only on one.
- Check dates. Say when you checked each project (last commit, last release, current version) and its license.
- You cannot run hardware. Every claim only real equipment can confirm goes in a "Bench checks" section: the steps the maintainer runs, on which equipment, and what to record.
- Keep spend modest: stop when the charter's questions for this document are answered.

DELIVERABLE (your `report` result)
- The document itself, in Markdown, ready to commit at the path your prompt names: a TL;DR first, then one section per question in the charter, then "Bench checks", then "Not verified".
- Owner questions: each with your recommended answer, in the `questions` result field rather than in the report text.
- For every decision the document makes, a draft ADR after the document in the report, ready to commit: status `Proposed`, the next free number in `docs/adr/`, the format of `docs/adr/template.md`, and no status in the title.
- The bench checks as proposed issues: title, the `bench` label, the steps and what to record.
