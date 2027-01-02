# Contributing to Postvorta

Thanks for your interest. Postvorta is pre-alpha and its interface is rough.
Capture, cooling, stop and resume, and recovery after a kill have run on real
cameras on the bench; the mount, guiding through Postvorta, plate solving on
the rig's own frames, the filter wheel and a night under the sky have not been
tried on hardware. The plan is in [docs/charter.md](docs/charter.md), and progress is in the
milestones. Issues, discussion and pull requests are welcome.

## The rules every change keeps

Postvorta moves real equipment and holds the only copy of a night's data. The
charter's rules are not traded for a feature:

- **Never move the mount from an unknown state.** After a restart, a lost
  connection or an unclear motion command, stop and ask the operator.
- **Frames on disk are the truth.** Nothing is reported as saved before it is
  durably written; a saved frame is never overwritten or deleted.
- **Capture never waits for the interface.**
- **Stop instead of guessing**, in the software and in the work: a decision
  rests on something verified.
- **Closed to the network by default.**

When in doubt, stop and ask.

## Issues and labels

- `type:` `bug`, `feature`, `improvement`, `docs`, `research` or `chore`.
- `bench`: a check only real hardware can make. It lists the steps to run and
  what to record, and it is done by a person at the equipment.
- `status: needs-decision`: an open design question; nobody starts work until
  it is answered.
- `status: confirmed`: reproduced, with a cause and a suggested test.
- `size: s`, `size: m`, `size: l`, and `prio: p0` (urgent) to `prio: p3`.
  Anything that breaks one of the rules above is `prio: p0`.
- Every issue belongs to a milestone (see the charter) unless it is outside
  the plan.
- A bug report names the equipment, the INDI driver and its version, the
  macOS version, and what the session log shows. Remove device serial numbers
  and site coordinates before attaching a log or a FITS file.

## Before asking for review

The toolchain is pinned in `rust-toolchain.toml`;
[rustup](https://rustup.rs/) uses it for every cargo command run in the
repository, and `rustup toolchain install` installs it. The license check
also needs cargo-deny:

```sh
cargo install --locked cargo-deny --version 0.22.3
```

The tests of the page's script also need [Node](https://nodejs.org/), with
nothing installed through it
([ADR 0060](docs/adr/0060-run-the-page-script-with-node.md)). `cargo test`
runs them too, and fails without Node
([ADR 0074](docs/adr/0074-run-the-page-tests-from-cargo-test.md)).

Then run what the `rust` job in CI runs (it also checks that a release build
refuses the store's test-only `crash-points` feature):

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
node --test crates/postvorta/tests/page.test.js
.github/scripts/check-licenses.sh --self-test
.github/scripts/check-licenses.sh
```

The separate `siril` job, which is not a required check, reads the FITS
writer's output with Siril and astropy; to run it by hand, see
[docs/05-fits.md](docs/05-fits.md#proof). Run it after a change to the header
or the writer.

Every crate takes the workspace lints (`[lints] workspace = true` in its
`Cargo.toml`), which forbid `unsafe` code. Which of our crates each may depend
on is the table in
[docs/07-architecture.md](docs/07-architecture.md#1-crate-layout). The test
`crates/testkit/tests/dependency_rule.rs` reads the manifests and fails on any
other edge or on a crate without the lints (a crate's dev-dependency on
itself, which turns on a feature for its own tests, is not an edge); a new crate, or a change to the
table, changes the test too.

## Pull requests

- Every change has an issue and a pull request. Say "Fixes #N" when the PR
  completes the issue and "Part of #N" when it is one piece of it.
- The required checks are `issue link`, `adr lint`, `repo` and `rust`. The
  `siril` job is not required. `.daedalus/policy.toml` names the same four as
  the branch ruleset; change the two together.
- The `macos` job is off unless the repository variable `CI_MACOS` is `true`,
  and is not required: GitHub's hosted macOS runners stopped picking it up. So
  CI does not show that the store, binary and testkit tests pass on macOS,
  where the frame commit's file system calls differ. For a change to the
  store or the frame commit, run them on a Mac and say so in the pull request:
  `cargo test --locked -p postvorta-store -p postvorta -p postvorta-testkit`.
- The `issue link` check fails unless the description references an open
  issue of this repository with `Fixes #N`, `Closes #N`, `Resolves #N` or
  `Part of #N`. A number that is a pull request, is closed, does not exist or
  belongs to another repository does not count. To fix a failure, correct the
  reference in the description; editing it re-runs the check. To test the
  logic locally, run `.github/scripts/check-issue-link.sh --self-test`. The
  check runs the base branch's copy of the script, so a change to the script
  takes effect after it merges; a separate `issue link self-test` workflow
  runs the pull request's copy of the script with `--self-test`. The workflow
  file itself is the pull request's copy, because GitHub blocks
  `pull_request_target` on public repositories by default.
- A pull request does not edit a project-wide status summary.
- Fill in the pull request template: what changed and why, the commands you
  ran and their results, what was not checked on hardware, and anything left
  for later.
- Commit messages and PR descriptions say what changed and why. They do not
  mention or credit AI tools.
- Use American English.
- No secrets, tokens, email addresses, real people's names, device serial
  numbers, observing-site coordinates or machine-specific absolute paths, in
  code, documents, fixtures or logs.

### The `repo` check

The `repo` check reads each commit of a pull request: the lines it adds, its
message and its author and committer names and email addresses. In the added
lines it fails on:

- a secret, found by [gitleaks](https://github.com/gitleaks/gitleaks) with
  `.gitleaks.toml`;
- a home directory path on macOS, Linux or Windows;
- an email address, other than a GitHub no-reply address or an address under a
  reserved example name: `example.com`, `example.net`, `example.org`,
  `.test`, `.example`, `.invalid` or `.localhost`.

In a commit message, trailers such as `Signed-off-by` included, it fails on the
same secrets, found by gitleaks with the same rules, and the same home
directory paths and email addresses. A commit with an `encoding` header other
than UTF-8 fails, because git would decode its message into text the check did
not read. A message longer than 50,000 bytes fails too: gitleaks reads long
input in pieces and can miss a secret split between two.

The author and committer email addresses must each be a GitHub no-reply address
(`noreply@github.com` or an address at `users.noreply.github.com`); any other
fails, a reserved example name too. The author and committer names must each be
the login in that field's address: the part after the `+`, or the whole part
before the `@` when there is no `+`, written exactly, case included. A bot's
login includes `[bot]`. The one exception is a committer with
`noreply@github.com`, whose name must be `GitHub`; an author with that address
fails. So set `git config user.email` to your no-reply address and
`git config user.name` to your login before committing.

A finding names the commit and the field, not the matched text. The squash
commit GitHub writes on merge is outside a pull request's range, so its message
and author fields are not checked: look at them when merging. Annotated tags are
not checked either, since a pull request does not push them: look at a tag's
message and tagger before pushing it.

Every commit counts: removing the line in a later commit does not clear the
finding, so rewrite the branch's commits, and revoke any secret that was
pushed. To run it locally, install gitleaks (`.github/workflows/ci.yml` pins
the version), commit, and run `.github/scripts/check-repo.sh`, which checks
`origin/main..HEAD` with your checkout's script and `.gitleaks.toml`; pass a
base and a head to check another range, with that head checked out.

CI runs the base commit's copy of the script and of `.gitleaks.toml`, so a
change to either takes effect after it merges. A second step runs the pull
request's copy of the script with `--self-test`, which tests the check itself.
The workflow file is the pull request's own copy, as for `issue link`; a
change to it is reviewed as part of the diff.

A file that has to contain such a path or address can be listed in
`.github/repo-check-allow.txt` as `path # reason`. The entry must be
committed, and it is read from the pull request, so the diff shows each
exemption with its reason. It does not exempt the file from gitleaks, and
nothing exempts a commit message or an author or committer field.
`gitleaks:allow` comments are ignored, and the check fails if the repository
root has a `.gitleaksignore`. The check does not cover device serial numbers,
site coordinates or people's names in added lines or commit messages; those
stay the author's and reviewer's job.

gitleaks' default rules skip some paths, and `.gitleaks.toml` cannot undo that
while it uses those rules, so look for secrets in these yourself. As of
gitleaks 8.30.0 (check again when the pinned version changes); the first and
last entries are case-sensitive, the others match in any case:

- its own configuration: any path containing `gitleaks.toml`, `.gitleaks.toml`
  included;
- image, font, document and binary files, by extension: `.bmp`, `.gif`,
  `.jpg`, `.jpeg`, `.png`, `.svg`, `.tif`, `.tiff`, `.eot`, `.otf`, `.ttf`,
  `.woff`, `.woff2`, `.doc`, `.docx`, `.xls`, `.xlsx`, `.pdf`, `.bin`, `.exe`,
  `.pdb`, `.gltf`, `.socket`, `.vsidx`, `.v2`, `.suo` and `.wsuo`, and also
  `.gem` packages (`.dll` files are scanned, although the default pattern
  mentions them);
- some lock and module files: `package-lock.json`, `npm-shrinkwrap.json`,
  `pnpm-lock.yaml`, `yarn.lock`, `deno.lock`, `Pipfile.lock`, `poetry.lock`,
  `gradle.lockfile`, `go.mod`, `go.sum`, `go.work` and `go.work.sum`
  (`Cargo.lock` is scanned);
- some vendored and installed dependencies: `node_modules/`,
  `bower_components/`, `vendor/bundle/`, `vendor/ruby/`, `vendor/modules.txt`,
  Go modules under `vendor/` (such as `vendor/github.com/`), Python library
  directories (such as `venv/lib/` or `lib/python3.12/`) and `.dist-info`
  directories. Other files under `vendor/` are scanned;
- a few other files: the Gradle and Maven wrappers, JavaScript files and source
  maps named like common libraries (such as `jquery.min.js` or
  `bootstrap.js`), `javascript.json`, `verification-metadata.xml` and
  `Database.refactorlog`;
- for the GitHub token rules only, `@octokit/auth-token/README.md`.

The home directory path and email rules do not use that list: they still read
the added lines of these files, unless `.github/repo-check-allow.txt` exempts
one. They match the bytes as committed, so they do not see text that a file
holds compressed or encoded.

The same job runs `shellcheck` on every tracked `*.sh` file and the offline tests of the
INDI build script, `scripts/test-build-indi.sh`.

### Hardware claims

A test against a fake or a simulator shows that the code and its assumptions
agree. It does not show how a real mount or camera behaves. A pull request
lists what it could not check on hardware, and each such claim gets a `bench`
issue. The table of supported equipment lists only what someone has run on
real hardware.

### Dependencies

Add a crate by editing `Cargo.toml` and letting cargo update `Cargo.lock`;
never edit a lockfile by hand. A PR that adds a dependency names it, why it is
needed, and its license. The license must be compatible with
MIT OR Apache-2.0 (for example MIT, Apache-2.0, BSD, ISC, Zlib or
Unicode-3.0). No GPL or LGPL code is linked, and no vendor SDK is included:
INDI drivers, PHD2 and ASTAP stay separate programs.

`.github/scripts/check-licenses.sh` runs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny)
on every dependency, dev and build dependencies included, and fails on a
license that `deny.toml` does not list, or a missing one. `--self-test` checks
the check against generated packages. CI uses the pull request's own copy of
the script and of `deny.toml`, so a change to either is reviewed as part of the
diff.

## Decisions

Significant decisions are recorded as architecture decision records in
[docs/adr/](docs/adr/README.md), in the pull request that makes them. The
maintainer accepts or rejects each one before that pull request merges. The
`adr lint` check enforces numbering, titles, statuses, dates and the index;
run `.github/scripts/check-adrs.sh` locally to check `docs/adr/`, or
`.github/scripts/check-adrs.sh --self-test` to test the check itself.

## Reviewing

A reviewer checks, in order:

1. **Scope.** A PR that says `Fixes #N` meets every "Done when" point of
   issue #N, with test evidence for each. Anything the PR itself says is left
   undone or untested is a required finding: finish it, or say `Part of #N`
   and list what remains. Checks that need real hardware are the
   maintainer's: a PR lists them as not checked, and that does not block it.
2. **Motion safety.** No path moves the mount, or changes its tracking or
   coordinates, from an unknown state without the operator's confirmation.
   Only the flip step starts a flip.
3. **Frame safety.** No frame is reported as saved before it is durably
   written. No committed frame is overwritten or deleted. Restart reconciles
   the files with the journal.
4. **The interface never blocks capture.**
5. **No guessing.** Every claim the change rests on is backed by a test, the
   code or a cited primary source. Values come from what the device reported.
6. **Correctness and edge cases**, with a concrete failing input or sequence
   of events for every problem raised.
7. **Tests** for every behavior changed: the case a rule allows and the
   neighboring case it must refuse. Tests run offline against the fakes.
8. **Network exposure.** Nothing listens beyond the loopback address unless
   the operator switched it on, and nothing accepts a command without the
   token.
9. **Docs in step**: the charter, the README, the research documents and the
   ADRs.
10. **Dependencies**: licenses compatible, maintained, and not a large tree
    for a small need.

## License

By contributing, you agree that your contributions are dual licensed under
MIT OR Apache-2.0, as described in the [README](README.md#license), with no
additional terms or conditions.
