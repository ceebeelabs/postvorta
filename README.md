# Postvorta

A deep-sky imaging session controller for the Mac: a headless Rust core that
runs the session, with a browser interface you can open from the Mac or a
tablet.

> **Status: pre-alpha.** The interface is rough, and the known limitations are
> listed in the docs.
>
> - **Proven on real hardware on the bench** (2027-01-01, macOS 27, INDI
>   2.2.6): capture sessions with a cooled mono camera (ASI1600MM Pro) and an
>   uncooled color camera (ASI294MC), cooling to a target, stop and resume,
>   and recovery after the program is killed mid-exposure. PHD2 looping on a
>   guide camera alongside capture.
> - **Not yet proven on hardware:** the mount, guiding through Postvorta,
>   plate solving on the rig's own frames, the filter wheel, and a night under
>   the sky.
>
> The plan is in [docs/charter.md](docs/charter.md), and the build follows its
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

Postvorta moves real equipment. The alpha is a **supervised** tool: you stay
with the telescope for the whole session. It will not run a night unattended. A
meridian flip happens only when you confirm it. After a crash, Postvorta starts
no further motion until you confirm, but the mount may go on moving, tracking
included.

Known limitations:

- **Supervised only.** If the Mac sleeps, loses power or crashes, Postvorta
  cannot act. Assume nothing else stops the mount; the driver's horizon limits
  are not protection.
- **A laptop must stay open and on mains power.** Closing the lid still puts it
  to sleep.
- **Verified with Siril only.** Not tested with WBPP.
- **Verified on one bench setup at most.** Only capture sessions with two
  cameras, cooling, stop and resume, recovery after a kill, and PHD2 looping on
  a guide camera have been run on real hardware. The mount, guiding through
  Postvorta, plate solving, the filter wheel and a night under the sky have
  not. The [hardware table](docs/hardware.md) has no entry for them yet.
- **Cameras that cannot be told apart.** Postvorta stops; two connected cameras
  of one model are unsupported, even with different serials. See
  [ADR 0004](docs/adr/0004-device-identity-and-roles.md).
- **Plain HTTP.** Anyone who can capture the traffic can use the token. Use a
  trusted network only, and never forward it to the internet.
- **PHD2 is open to the network.** It listens on every interface, on port 4400,
  with no authentication. Keep that network trusted.
- **A pulled camera cable is not reported by the driver.** Readings freeze,
  the temperature included, and a cooler shown as on stays shown as on. Postvorta
  stops at the exposure deadline.
- **Restarting `indiserver` switches the cooler off.** The camera warms
  unramped, and the session must cool again.
- **A cooling target the camera cannot reach.** The driver stays Busy and
  Postvorta waits until the cooling deadline.
- **Extra tabs on one device can stall**, their Stop button too. Keep one tab
  open.

The software is provided without warranty of any kind; see the licenses.

## Running the alpha

Only the checks in the status note at the top have been run on real hardware; the rest of these steps have not. The research documents
linked below say what is not verified and which bench check will tell.

### Install

Install in this order, on a Mac with Apple silicon.

**1. INDI.** Build the pinned release, v2.2.6, with the script. It needs the
Xcode Command Line Tools and some Homebrew libraries, and lists the ones that
are missing; [docs/01-indi.md](docs/01-indi.md#building) has the details.

```sh
scripts/build-indi.sh --dir ~/indi-work --prefix ~/indi-2.2.6
```

The script builds `indiserver` with the option that should keep it to this Mac.
Going by INDI's source, a build without it listens on every network interface.
Neither has been tried.

**2. PHD2 and its profile.** Install [PHD2](https://openphdguiding.org/). In
PHD2, make an equipment profile for guiding:

- Choose the guide camera explicitly, through PHD2's own ZWO driver. With more
  than one ZWO camera attached and none chosen, PHD2 may open the imaging
  camera, which silently breaks the INDI side until the INDI server is
  restarted.
- Make one profile for each guide camera, with PHD2's wizard. Do not change the
  camera in an existing profile: on macOS 27 the Intel build hangs for good on
  its "image scale changed" alert and must be killed.
- Set the mount to the INDI mount, on the same INDI server. A guide cable (ST-4)
  is not supported.
- Set the profile's Dither Scale to 1.
- Leave PHD2's event server on, as it is by default.

The macOS build of PHD2 is Intel only and runs under Rosetta. macOS 27 says it
will not open in macOS 28, so stay on macOS 27 until
[#589](https://github.com/ceebeelabs/postvorta/issues/589) is settled.

Note the profile's name, the guide camera's frame size and the names PHD2 shows
for the camera and the mount: the configuration needs them. See
[docs/03-guiding.md](docs/03-guiding.md#3-profiles-and-camera-selection).

**3. ASTAP and a star database.** Get the command-line build for Apple silicon,
`astap_command-line_version_macOS_M1.zip`, from ASTAP's
[macOS installer folder](https://sourceforge.net/projects/astap-program/files/macOS%20installer/).
Put its program at `/usr/local/bin/astap_cli`, or name its path in the
configuration. Gatekeeper blocks the downloaded program; clear it with
`xattr -d com.apple.quarantine <path to astap_cli>`. Ad hoc signing alone does
not ([docs/04-plate-solving.md](docs/04-plate-solving.md#4-installing-and-running-on-macos-with-apple-silicon)).
Then install a [star database](https://sourceforge.net/projects/astap-program/files/star_databases/)
that suits the height of your field: D50 for 0.2° to 6°, D80 from 0.15° to
0.2°. This guide does not identify a suitable database for a field below 0.15°.
The database's `.pkg` installs to `/usr/local/opt/astap/`.

**4. Postvorta.** Install [rustup](https://rustup.rs/), then in a clone of this
repository:

```sh
cargo build --release --locked -p postvorta
```

The program is `target/release/postvorta`.

### Configure

Make a folder for the sessions. This is the **data root**: it has no default,
and Postvorta does not create it. Each session gets its own folder in it, with
its journal and frames. Then copy the example configuration:

```sh
mkdir -p ~/Library/Application\ Support/Postvorta
cp -n docs/config.example.toml ~/Library/Application\ Support/Postvorta/config.toml
```

Edit the copy; `--config <path>` names another file. The example explains every
key.

- Set `data_root` to your folder.
- Name the camera, and the filter wheel or `none = true`, by their INDI names,
  and set every key under `[deadlines]` that applies. `cooler_command_seconds`
  bounds only the camera acknowledging the cooling target; the cooldown itself
  is bounded by `cooling_wait_seconds`, so the second is the longer of the two.
- With a mount, also fill in `[mount]`, `[phd2]`, `[centering]` and
  `[meridian]`, and set `field_height_degrees` or `focal_length_mm` under
  `[solver]`.

Most timings and limits have no default, because none has been measured. Choose
them for your rig: the numbers in the example only show the form. A session does
not start while a required key is missing, and the refusal names it.

### Start

1. **The INDI server.** Attach and power every camera first: `indi_asi_ccd`
   looks for newly attached cameras for 60 seconds only. Then start the server
   and wait for its devices.

   ```sh
   PATH=~/indi-2.2.6/bin:$PATH indiserver -r 0 -v indi_eqmod_telescope indi_asi_ccd indi_asi_wheel
   ```

2. **The mount.** With another INDI client, select the EQMod driver's serial
   port (it starts out set to a network connection), set the site location and
   time, and unpark the mount. Postvorta does none of these. Name the mount's
   port; another USB serial device, a powerbox for example, also appears as a
   `/dev/cu.usbserial-*` port. How the mount connects, by its own USB port or,
   on the earlier EQ6-R Pro, by an EQMOD cable, is in
   [docs/02-mount.md](docs/02-mount.md#connection).
3. **PHD2.** Start it, and leave connecting its equipment to Postvorta. It stops
   if PHD2 has equipment connected under another profile.
4. **Postvorta.**

   ```sh
   target/release/postvorta
   ```

   It prints the address to open in a browser, by default
   <http://127.0.0.1:8080>. Log in with the token.

### After a knocked camera cable

1. Press Stop in the browser.
2. Restart `indiserver`, with the cameras attached and powered first.
3. Restart Postvorta.
4. Open the session.

A stale Alert on the exposure property blocks new exposures until the server
is restarted, so restarting Postvorta alone is not enough.

### The token

```sh
target/release/postvorta token            # print the token, making one if none
target/release/postvorta token --rotate   # replace it
```

The token is needed on this Mac too. It is kept in
`~/Library/Application Support/Postvorta/token`, readable by you only.
Rotating it ends the old token and every login made with it.

To reach Postvorta from a tablet, set `listen` in the configuration, or start it
with `--listen <address:port>`, and list in `host_names` the names the tablet
uses for this Mac. This opens it to that network over plain HTTP. The browser sends
the token cookie to every service on the same host name, whatever its port, so
log in only if you trust all of them
([ADR 0050](docs/adr/0050-cookie-and-other-ports-on-the-same-host.md)).

### The log

Postvorta appends to `~/Library/Logs/Postvorta/postvorta.log`. When it starts
and the file has reached 1 MiB, it first renames it to `postvorta.log.1`,
replacing the one from before. The size is checked only then, so a file can pass
it during a run.

## The rules it keeps

- Never move the mount from an unknown state.
- Frames on disk are the truth: a frame is not reported as saved until it is
  durably written, and a saved frame is never overwritten.
- Capture never waits for the interface.
- Stop instead of guessing.
- Closed to the network unless you open it.

The full list, the alpha's scope and the research plan are in the
[charter](docs/charter.md).

## Credits

Plate solving is done by [ASTAP](https://www.hnsky.org/astap.htm), a separate
program that you install. Its D05, D20, D50, V50 and G05 star databases are
extracts of Gaia DR3 and are credited to ESA/Gaia/DPAC.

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
