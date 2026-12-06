# Postvorta

A deep-sky imaging session controller for the Mac: a headless Rust core that
runs the session, with a browser interface you can open from the Mac or a
tablet.

> **Status: pre-alpha. Nothing works end to end yet.** The plan is in
> [docs/charter.md](docs/charter.md), and the build follows its
> [milestones](docs/charter.md#milestones). The research documents are in
> [docs/](docs/), and the decision records in [docs/adr/](docs/adr/README.md).

## What it is for

Start a sequence on the Mac, check it from a tablet, and after an
interruption see exactly which exposures are usable and what needs your
attention.

Postvorta does not replace your drivers, guider or plate solver. It
coordinates programs that already do those jobs:

| Job | Program |
| --- | --- |
| Camera, filter wheel and mount | an [INDI](https://www.indilib.org/) server |
| Guiding and dithering | [PHD2](https://openphdguiding.org/) |
| Plate solving | [ASTAP](https://www.hnsky.org/astap.htm) |

## Read this before you point it at a telescope

Postvorta will move real equipment. When it exists, the alpha will be a
**supervised** tool: you stay with the telescope for the whole session.

- It will not run a night unattended. A meridian flip happens only when you
  confirm it, and after a crash nothing moves until you say so.
- If the Mac sleeps, loses power or crashes, Postvorta cannot protect the
  mount. A laptop must stay open and on mains power.
- There is no automatic tracking limit after a meridian flip.
  [ADR 0037](docs/adr/0037-second-side-tracking-limit.md) decides on one, but
  it is not built yet. The mount can keep tracking toward the horizon, for
  example while the sequence waits for you.
- The interface uses plain HTTP. Anyone who can capture the network's traffic
  can read the access token and use it. Open Postvorta to a trusted network
  only, and never forward it to the internet.
- Output will be verified with Siril only at first.
- Only equipment that someone has run on real hardware will be listed as
  supported, in the [hardware table](docs/hardware.md).
- Two connected cameras of the same model are unsupported, even when their
  serial numbers differ ([ADR 0004](docs/adr/0004-device-identity-and-roles.md)).

The software is provided without warranty of any kind; see the licenses.

## The rules it keeps

- Never move the mount from an unknown state.
- Frames on disk are the truth: a frame is not reported as saved until it is
  durably written, and a saved frame is never overwritten.
- Capture never waits for the interface.
- Stop instead of guessing.
- Closed to the network unless you open it.

The full list, the alpha's scope and the research plan are in the
[charter](docs/charter.md).

## The name

Postvorta is a figure of Roman religion who looks back at what has already
happened. A telescope collects old light.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: see
[SECURITY.md](SECURITY.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in this work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
