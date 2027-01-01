# INDI on macOS

All projects and pages were checked on **2026-12-05**. This is research from documentation and source. Nothing was built or run, and no hardware was touched.

## TL;DR

**Recommendation: for the alpha, build INDI core and `indi-3rdparty` from source at tag `v2.2.6` on the Mac, and run `indiserver` by hand.** See [ADR 0003](adr/0003-indi-on-macos.md). Device identity and camera ownership are in [ADR 0004](adr/0004-device-identity-and-roles.md), image transfer in [ADR 0005](adr/0005-stream-image-data.md).

### Installing, the rig and the fallback

- **Drivers:** `indi_eqmod_telescope` (EQ6-R Pro), `indi_asi_ccd` (ZWO cameras), `indi_asi_wheel` (ZWO filter wheel).
- **Known to work:** none of the three is confirmed on Apple silicon with this rig. Upstream CI builds them, which is not a run against hardware.
- **KStars bundle:** users report that the Apple silicon 3.8.5 DMG lacks the ZWO drivers. Whether 3.8.6 includes them is unconfirmed.
- **Network:** from the source, `indiserver` 2.2.6 listens on **all interfaces** unless compiled with `SSH_TUNNEL`.
- **Mount USB:** Sky-Watcher ships Prolific drivers, for Windows only, and states no Mac support. Whether macOS needs a driver is unconfirmed.
- **ASI120MM:** the original USB 2 model has a known compatibility problem with some computers. Identify the variant before buying or flashing anything. What to do with it is decided after [B5](#bench-checks); nothing is flashed as part of the project and nothing is bought now.
- **Fallback:** a 64-bit Raspberry Pi at the mount running INDI and PHD2, with full frames still written on the Mac. The hardware is bought only if B1, B3, B4 or B5 fails.

### Protocol, image data, identity and sharing the camera

- **Protocol.** INDI is an asynchronous XML stream with no request and response pairing. A property's `timeout` is not a usable deadline: `CCD_EXPOSURE` declares 60 s but accepts up to 3600 s. Postvorta needs its own deadlines, and treats everything as unknown after any connection loss.
- **Image data.** Over TCP a frame arrives as base64. A 4656×3520 16-bit FITS frame is about **44.3 MB on the wire** and 32.8 MB decoded. It can be decoded into the temporary file with bounded buffers, the header rebuilt on the way ([ADR 0019](adr/0019-core-builds-fits-files.md)). By default `indiserver` shuts down a client that falls more than 128 MiB behind, about three unread frames.
- **Identity.** Names come from the model, plus ` 1`, ` 2` for duplicates, so they are not identity. The ZWO driver exposes `Serial Number.SN` when the SDK returns one, and only while the device is connected. Assign the camera and filter wheel roles by device name and verify by serial. Stop on any mismatch. The mount is identified by its device name only ([ADR 0089](adr/0089-identify-the-mount-by-its-device-name-only.md)).
- **Sharing.** I found no lock between PHD2 and INDI in the files I read. The INDI ZWO driver **briefly opens every new camera it finds** to read its serial, including the guide camera. For the alpha: PHD2 uses its own ZWO support, Postvorta never connects the guide camera in INDI, and the INDI server starts first. This rests on a bench check that has not run ([B10](#bench-checks)).

### Good / Better / Best

| Level | What | PR-sized split |
| --- | --- | --- |
| **Good** (recommended) | Pinned source build, documented steps, `indiserver` started by hand | PR 1: commit this document and ADR 0003. PR 2: after the bench checks, record results and the hardware table |
| Better | A script in the repository that builds the pinned tags with only the needed drivers | One PR: script plus usage notes |
| Best | An upstream package or KStars DMG that ships all three drivers for arm64 | No Postvorta code; revisit the ADR when one passes the bench checks |

For identity and image data: **Good** (alpha): ADRs 0004 and 0005. **Better**: a Unix-socket or shared-memory transfer if loopback cost proves too high. **Best**: an upstream driver change exposing the serial before connect.

PR-sized split for the later code: (1) INDI parser, property model and fake; (2) streaming BLOB receiver into a temporary file; (3) role assignment and serial verification.

## Installing and running INDI on Apple silicon

### Sources of the software

| Source | State | Verdict |
| --- | --- | --- |
| Source build | [INDI v2.2.6](https://api.github.com/repos/indilib/indi/releases/latest) and [indi-3rdparty v2.2.6](https://api.github.com/repos/indilib/indi-3rdparty/releases/latest), both released 2026-12-01 with no binary assets seen for INDI core. The [INDI README](https://github.com/indilib/indi) has macOS build steps | **Use** |
| KStars DMG | [3.8.6](https://kstars.kde.org/download/), 2026-12-01, with an [Apple silicon DMG](https://kstars.kde.org/download/macos/) for macOS 11 or later. [indilib.org](https://indilib.org/download.html) says INDI comes with it | Not yet: ZWO drivers unconfirmed |
| Homebrew | The [official getting-started page](https://docs.indilib.org/getting-started/) says `brew tap indilib/indi` and `brew install indi-bin`. The [tap](https://github.com/indilib/homebrew-indi) was [last changed 2017-11-30](https://api.github.com/repos/indilib/homebrew-indi/commits?per_page=1), its [libindi formula](https://raw.githubusercontent.com/indilib/homebrew-indi/master/libindi.rb) says `1.4.1-dev`, and I saw no `indi-bin` or ASI formula in it | Do not use |
| MacPorts | A search excerpt of the [port page](https://ports.macports.org/port/indi/) shows 1.9.4; page not read directly | Not considered further |

Project state: `indi` [last commit 2026-12-04](https://api.github.com/repos/indilib/indi/commits/master); `indi-3rdparty` [last commit 2026-12-05](https://api.github.com/repos/indilib/indi-3rdparty/commits?per_page=1). GitHub [lists both as LGPL-2.1](https://api.github.com/orgs/indilib/repos?per_page=100&sort=pushed) at repository level; `indi` also carries [other licenses](https://github.com/indilib/indi), including GPL-2.0. Postvorta links none of it. The ZWO libraries come with [their own license file](https://api.github.com/repos/indilib/indi-3rdparty/contents/libasi), which I did not read.

### The KStars DMG gap

- The 3.8.3 announcement said the [arm64 build may include fewer native drivers](https://mail.kde.org/pipermail/kstars-devel/2026-June/007973.html) than the Intel one, because some vendor SDKs lacked arm64 libraries.
- [KDE bug 526895](https://bugs.kde.org/show_bug.cgi?id=526895) reports ZWO drivers missing from the 3.8.5 arm64 DMG. It is closed as "not a bug", and follow-up moved to [indi-3rdparty issue 1396](https://api.github.com/repos/indilib/indi-3rdparty/issues/1396).
- Issue 1396 was closed on 2026-10-11 after a maintainer [announced library fixes](https://api.github.com/repos/indilib/indi-3rdparty/issues/1396/comments). A later comment (2026-10-24) says the KStars packaging recipes still used `v2.2.5`.
- [KDE bug 528851](https://bugs.kde.org/show_bug.cgi?id=528851) (open) reports `indi_asi_ccd` still missing from the 3.8.5 DMG as of 2026-11-27. One commenter says the Intel build still runs the ZWO camera. These are user reports.
- I found nothing either way about 3.8.6.

### Building

#### With the script

> **Not checked on the reference rig.** [`scripts/build-indi.sh`](../scripts/build-indi.sh) has never built INDI: its tests replace git, CMake and the other tools with stand-ins. This marking stays until bench check B1 ([#30](https://github.com/ceebeelabs/postvorta/issues/30)) records a run.

```sh
scripts/build-indi.sh --dir ~/indi-work --prefix ~/indi-2.2.6 --dry-run   # print the commands
scripts/build-indi.sh --dir ~/indi-work --prefix ~/indi-2.2.6
```

**Before running it,** install the Xcode Command Line Tools, and with Homebrew: `cfitsio`, `libnova`, `libusb`, `gsl`, `jpeg`, `fftw` and `libev`. The commands `git`, `cmake`, `make` and `pkg-config` must be on the `PATH`; the v2.2.6 CMake files require `pkg-config`, and Ninja is not used. The script lists what is missing and stops. It also stops if `/usr/local` or Homebrew (other than the prefix itself) already holds INDI headers, which the build could pick up.

**What it does**

- Clones `indi` and `indi-3rdparty` at `v2.2.6` into `--dir`, and stops unless the tag and the checkout are `ac03943d4cb5c54c8e87f07c3e560c788f8891a3` and `69c258c96626728703cc781c081c58346a9342fb`, with no local changes.
- Builds and installs INDI core, then the ZWO vendor libraries, then the ZWO and EQMod drivers, all for arm64. Every other `WITH_` option of `indi-3rdparty` is off. The two packages also build parts the rig does not use, such as the ZWO focuser and other Sky-Watcher mount drivers.
- Compiles core with `-DSSH_TUNNEL` (see "Running").
- Checks that `indiserver` and the three drivers were installed, then prints the versions.

**Limits**

- It never uses `sudo` or runs `brew`. The prefix must be writable by you; whether `/usr/local` is on your Mac is not checked. A prefix other than `/usr/local` is allowed by [ADR 0039](adr/0039-operator-named-install-prefix.md).
- It writes under `--dir` and `--prefix`, and points `TMPDIR` into `--dir`. Whether git, CMake or Apple's tools also write caches elsewhere is not checked.
- `--dir/build` must not exist, so every build starts from scratch. The sources are kept and verified again.
- Neither path may contain spaces.
- The caller's `CC`, `CXX`, compiler and linker flags, `CMAKE_PREFIX_PATH` and `DESTDIR` are ignored.
- CMake may use optional libraries it finds on the Mac, such as ERFA for one alignment plugin, so two Macs can differ there.
- It does not build or run upstream's tests (they download GoogleTest), the Qt client or the examples.

#### By hand

This follows the sequence upstream CI uses ([core workflow](https://raw.githubusercontent.com/indilib/indi/master/.github/workflows/macos.yml), [3rd-party workflow at v2.2.6](https://raw.githubusercontent.com/indilib/indi-3rdparty/v2.2.6/.github/workflows/macos.yml)). **I have not run it.**

1. Install the Xcode Command Line Tools and Homebrew. [`requisites-install.sh`](https://raw.githubusercontent.com/indilib/indi/v2.2.6/scripts/requisites-install.sh) installs the dependencies, including `libusb`, `cfitsio`, `libnova`, `gsl`, `libev` and `qt@5`.
2. Check out `indi` and `indi-3rdparty` at `v2.2.6`, side by side.
3. Core: run `requisites-install.sh`, `indi-core-build.sh`, `indi-core-package-build.sh`, `indi-core-install.sh` and `indi-core-test.sh` from `indi/scripts/`.
4. Vendor libraries first: with `CMAKE_OSX_ARCHITECTURES=arm64`, run `indi-3rdparty-libs-build.sh` and `indi-3rdparty-libs-install.sh`.
5. Drivers: run `indi-3rdparty-build.sh` and `indi-3rdparty-install.sh`. I suggest keeping the architecture variable set, because [`indi-asi` tests it](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/CMakeLists.txt); CI sets it only for step 4.

The README says to install under `/usr/local`. KStars [looks there by default](https://raw.githubusercontent.com/KDE/kstars/master/kstars/auxiliary/ksutils.cpp) on macOS (`/usr/local/bin/indiserver`, `/usr/local/share/indi`). For vendor libraries with install-name problems, `indi-3rdparty` has a [`FIX_MACOS_LIBS` option](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/README.md).

### Running

```sh
indiserver -r 0 -v indi_eqmod_telescope indi_asi_ccd indi_asi_wheel
```

- `-r 0` stops the server from restarting a driver that closes ([ADR 0025](adr/0025-no-automatic-driver-restart.md)).
- Default port 7624; `-p` changes it, `-f` takes a FIFO to start and stop drivers, and `-r` caps driver restarts ([usage text](https://raw.githubusercontent.com/indilib/indi/master/indiserver/indiserver.cpp), [docs](https://docs.indilib.org/indiserver/)).
- **Listen address:** [`TcpServer.cpp` at v2.2.6](https://raw.githubusercontent.com/indilib/indi/v2.2.6/indiserver/TcpServer.cpp) binds `INADDR_LOOPBACK` only if `SSH_TUNNEL` is defined, and `INADDR_ANY` otherwise. Neither the [top-level](https://raw.githubusercontent.com/indilib/indi/v2.2.6/CMakeLists.txt) nor the [`indiserver`](https://raw.githubusercontent.com/indilib/indi/v2.2.6/indiserver/CMakeLists.txt) CMake file mentions it. The [docs page](https://docs.indilib.org/indiserver/) says only local connections are accepted by default, which conflicts with the source. The usage text lists no authentication option.
- Compiling core with `-DSSH_TUNNEL` should restrict it to loopback. This is read from the code, not tested. `scripts/build-indi.sh` passes it in `CMAKE_CXX_FLAGS`, which the v2.2.6 CMake files append to; I did not confirm that upstream's build scripts pass extra compiler flags through.
- With a prefix other than `/usr/local`, put its `bin` directory first on the `PATH` when starting the server, as the build script prints: `indiserver` starts drivers by name ([`LocalDvrInfo.cpp`](https://github.com/indilib/indi/blob/v2.2.6/indiserver/LocalDvrInfo.cpp)). Not run.
- **Decided on issue #2:** the alpha's server listens on loopback only, verified by [B2](#bench-checks).

### Which drivers work

| Device | Driver | Built for arm64? | Run on Apple silicon? |
| --- | --- | --- | --- |
| EQ6-R Pro | `indi_eqmod_telescope` ([CMake](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-eqmod/CMakeLists.txt)) | Enabled by default, CI green | Not confirmed |
| ZWO cameras | `indi_asi_ccd` (also built: `indi_asi_single_ccd`) | Enabled by default, CI green | Only an [unmerged pull request](https://github.com/indilib/indi/pull/2501)'s author reports a working ZWO camera on macOS 15 arm64; model not confirmed |
| ZWO filter wheel | `indi_asi_wheel` | Same package as the camera | Not confirmed |
| ZWO ST4 USB adapter | `indi_asi_st4` | [Excluded on arm64](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/CMakeLists.txt) | Not part of the reference rig |

- Both ASI and EQMod are [on by default with no Apple exclusion](https://raw.githubusercontent.com/indilib/indi-3rdparty/v2.2.6/CMakeLists.txt).
- `libasi` has a [`mac_arm64` directory](https://api.github.com/repos/indilib/indi-3rdparty/contents/libasi), updated [up to 2026-10-11](https://api.github.com/repos/indilib/indi-3rdparty/commits?sha=v2.2.6&path=libasi/mac_arm64&per_page=5) within `v2.2.6`.
- Recent macOS workflow runs succeeded for [`indi`](https://api.github.com/repos/indilib/indi/actions/workflows/macos.yml/runs?per_page=5&branch=master) and [`indi-3rdparty`](https://api.github.com/repos/indilib/indi-3rdparty/actions/workflows/macos.yml/runs?per_page=5&branch=master). I did not match a run to the `v2.2.6` commit. The 3rd-party workflow runs no tests.

### Decided source

The alpha uses the pinned source build at `v2.2.6` ([ADR 0003](adr/0003-indi-on-macos.md)). [B6](#bench-checks) is run as well, and the choice is revisited if a packaged build ships all three drivers and passes the same checks.

## Known problems with the reference rig

### Mount USB serial

- **Vendor position:** Sky-Watcher USA says it [does not currently offer Mac support](https://www.skywatcherusa.com/pages/firmware-and-software) for firmware updates or mount control. It lists two Windows Prolific drivers for EQ6-R: one for units up to November 2020, one from December 2020. So the chip family differs by production date, or at least the driver does.
- **Chip:** the page names no chip model. A [blog post](https://tinypatchofsky.com/eq6-r-pro-direct-usb-connection-how-to) and a [gist](https://gist.github.com/217ac492bc2b127c6645ce033463d265) (community sources) report USB ID `067b:2303` on older units and `067b:23d3` on newer ones. The Linux kernel names [`23d3` as PL2303GL](https://raw.githubusercontent.com/torvalds/linux/master/drivers/usb/serial/pl2303.h). Which one this mount has is a bench check.
- **macOS driver:** Prolific offers a [Mac driver](https://prolificusa.com/product/pl2303gs-usb-full-uart-bridge-controller/), also on the Mac App Store, that lists PL2303GL and macOS up to 15. The same page says it is for `VID_067B&PID_2303` only, which conflicts for a `23d3` unit. It mentions neither Apple silicon nor any later macOS. **Whether current macOS drives either chip without it is not confirmed.**
- **Port variants:** the [global Sky-Watcher page](https://skywatcher.com/product/eq6r-pro/) describes an RS232 port with the cable to the hand controller, and no native USB port. A search excerpt of the [US product page](https://www.skywatcherusa.com/products/eq6-r-pro) mentions a supplied USB-B cable (direct fetch was rate-limited). Check the physical unit.
- **Baud rate:** [forum posts](https://indilib.org/forum/stellarmate/8412-trouble-with-the-eq6r-pro-usb-port-and-eqmod.html) say 115200 for the mount's own USB port and 9600 for an EQDir cable or the hand controller. Forum only.
- **Linux, relevant to the fallback:** the same community sources say older kernels did not support the `23d3` chip.

### ASI120MM

Three cameras are easy to confuse: the original ASI120MM (USB 2), the ASI120MM-S (USB 3) and the ASI120MM Mini (USB 2, a different product).

**Original USB 2**
- ZWO staff [wrote on the ZWO forum](https://bbs.zwoastro.com/d/22029-asi120mm-usb20-update-tool-and-firmware) (2025-04-29) that firmware updates are released only for the old ASI120MM/MC USB 2.0, for some newer computers that do not recognize it, and are unnecessary if the camera works.
- ZWO's general [Firmware Upgrade Tool](https://www.zwoastro.com/software/firmware-upgrade-tool/) is V1.4 (2026-07-07). Its Mac download is labeled Intel, and the page does not say it supports the ASI120.
- The INDI driver [warns that the firmware might need the "compatible" update](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/asi_base.cpp) when an exposure fails. It also forces 8-bit for 8-bit ASI120 models.

**USB 3 (ASI120MM-S)**
- ZWO's [product page](https://astronomy-imaging-camera.com/product/asi120mm-s/) says it works with USB 2.0 hosts and has an ST4 port. Its macOS statement is an old support reply, not a specification.
- I found no primary source for a Mac-specific failure or a firmware history. That is an absence of evidence, not proof that it works.

**Decided on issue #2:** what to do about this camera is decided after [B5](#bench-checks) shows which model it is. Nothing is flashed as part of the project and nothing is bought now.

## Fallback: an INDI server at the mount

Use this if the Mac-hosted setup fails its bench checks. Not tested. No fallback hardware is bought now; it is bought only if [B1, B3, B4 or B5](#bench-checks) fails.

**Computer:** a 64-bit Raspberry Pi 4 or 5 with [Astroberry OS](https://github.com/astroberry-official/astroberry-os), which bundles INDI, 3rd-party drivers and PHD2 (GPL-3.0, [pushed 2026-12-05](https://api.github.com/repos/astroberry-official/astroberry-os); release version not confirmed). [indilib.org](https://indilib.org/download.html) points Raspberry Pi users to the Astroberry repository, and offers an Ubuntu PPA for other small computers.

**Cables**

| From | To |
| --- | --- |
| Imaging camera, color camera, filter wheel (USB) | Small computer |
| Guide camera (USB) | Small computer |
| Mount (USB) | Small computer |
| Small computer | Mac, by network; wired Ethernet preferred |
| Optional ST-4 cable | Guide camera's ST4 port to the mount's [autoguider port](https://skywatcher.com/product/eq6r-pro/) |

**Guide pulses:** by default, PHD2 sends them through the INDI mount driver on the small computer, over the mount's USB cable. PHD2's manual [recommends an ASCOM or INDI mount connection](https://openphdguiding.org/man/Basic_use.htm). The alternative is the ST-4 cable with PHD2's "On Camera" mount, plus an auxiliary mount connection for pointing information.

**PHD2:** on the small computer, next to the guide camera, so the guide loop does not cross the network. The core on the Mac would reach PHD2's event server over the network; its listen address and access control belong to `docs/03-guiding.md` and are not verified.

**Full frames:** written on the Mac by the core, with the same commit rules as the local setup. The camera driver's [`UPLOAD_MODE` defaults to Client](https://raw.githubusercontent.com/indilib/indi/v2.2.6/libs/indibase/indiccd.cpp), which sends frames to the client. A 16-megapixel 16-bit frame is about 32 MB of pixel data, so measure transfer time. Memory and encoding are under [Image data](#image-data).

**Network:** `indiserver` has no authentication option, and a default build is open to the whole network. Build or confirm it as loopback-only and use the [SSH tunnel the docs describe](https://docs.indilib.org/indiserver/) (`ssh -L 7624:localhost:7624 user@host`).

**Safety:** if the link drops, the small computer, and possibly tracking and guiding, carry on. The core must treat the mount's state as unknown on reconnect and wait for the operator.

## Sources and versions

These cover the sections from here to the bench checks. All checked 2026-12-05. Source was read from the `master` branches, except where a link names `v2.2.6`, through a page-to-text tool, so citations name files and functions, not lines. An installed release may behave differently.

| Project | State seen | License seen |
| --- | --- | --- |
| [indilib/indi](https://github.com/indilib/indi) | [last commit 2026-12-04](https://github.com/indilib/indi/commits/master); [release 2.2.6](https://github.com/indilib/indi/releases), dated "01 Dec" (year not shown) | [LGPL-2.1 and others](https://github.com/indilib/indi) |
| [indi-3rdparty, `indi-asi`](https://github.com/indilib/indi-3rdparty/tree/master/indi-asi) | [last commit seen 2026-11-16](https://github.com/indilib/indi-3rdparty/commits/master/indi-asi) | [LGPL](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/COPYING.LGPL) |
| [PHD2](https://github.com/OpenPHDGuiding/phd2) | [last commit to `cam_zwo.cpp` 2026-02-01](https://github.com/OpenPHDGuiding/phd2/commits/master/src/cam_zwo.cpp); latest release not confirmed | [BSD-3-Clause](https://github.com/OpenPHDGuiding/phd2) |

"Spec" below means the [INDI protocol 1.7 white paper](http://docs.indilib.org/protocol/INDI.pdf) (2007).

## The protocol

### Messages (spec)

The transport is a reliable byte stream, TCP port 7624 by default. Participants must expect any message at any time and ignore what they do not understand. A server must present unique device names to a client.

| Direction | Elements | Use |
| --- | --- | --- |
| Client to server | `getProperties version="1.7"` | Ask for definitions. No order or time frame is promised. |
| Client to server | `newTextVector`, `newNumberVector`, `newSwitchVector`, `newBLOBVector` | Request a change. Send all members of number and text vectors. |
| Client to server | `enableBLOB` | `Never` (default), `Also`, `Only`. |
| Server to client | `def*Vector` | Define a property: state, permission, and optional timeout. |
| Server to client | `set*Vector` | Update. May carry only changed members. An absent `state` means no change. |
| Server to client | `delProperty` | With `name`: one property is gone. Without: the whole device is gone. |
| Server to client | `message` | Human-readable text. Do not drive logic from it. |

### States and permissions (spec)

States are `Idle`, `Ok`, `Busy`, `Alert`. After sending `new*`, the client treats the property as `Busy` until the device says otherwise. It does not decide success by comparing values. Permissions are `ro`, `wo`, `rw` (switches: the spec's text lists read-only or read-write; lights have none). They are hints; the device enforces them.

### Timeouts

`timeout` is the worst-case time to effect a change, defaults to 0 and does not apply to read-only properties (spec). The drivers do not make it reliable enough to use as a deadline: [`indiccd.cpp`](https://github.com/indilib/indi/blob/master/libs/indibase/indiccd.cpp) `initProperties` gives `CCD_EXPOSURE` a timeout of 60 while its value ranges from 0.01 to 3600 s. Postvorta sets its own deadline for each operation (for an exposure: duration plus a margin measured on the bench). An expired deadline means **outcome unknown**, never success or failure, and the command is not resent.

### What the camera reports

- **Connection.** `CONNECTION` is not set to `Busy` by the base driver. A successful connect gives `Ok`, a disconnect `Idle`, a failure `Alert` ([`defaultdevice.cpp`](https://github.com/indilib/indi/blob/master/libs/indibase/defaultdevice.cpp)). Treat a device as connected only when the `CONNECT` switch is `On` and the state is `Ok`.
- **Exposure.** `CCD_EXPOSURE` goes `Busy` while counting down, `Ok` on completion, `Alert` on failure, and `Idle` after a successful abort ([`indiccd.cpp`](https://github.com/indilib/indi/blob/master/libs/indibase/indiccd.cpp), [`indiccdchip.cpp`](https://github.com/indilib/indi/blob/master/libs/indibase/indiccdchip.cpp)).
- **Cooling (measured on one ASI1600MM Pro, `indi_asi_ccd` 2.8, INDI 2.2.6, 2027-01-01; not known for other cameras or drivers).** On a new `CCD_TEMPERATURE` the driver sets the property `Busy` at once, turns the cooler on by itself and reports `CCD_COOLER` `COOLER_ON`. It keeps `CCD_TEMPERATURE` `Busy` for the whole cooldown (255 s and 362 s seen) and answers `Ok` when the reading is at the target, within the 0.2 of `CCD_TEMP_RAMP` `RAMP_THRESHOLD`. The reading moves in steps of 0.5 °C. A new target can arrive while the property is still `Busy` from an earlier one. Not seen: the answer for a target the cooler cannot reach. `indi_getprop` does not list `CCD_COOLER`, which the driver defines write-only, but the client receives its updates. So the cooler command is answered by the `Busy` (or `Ok`) that follows it with the cooler reported on, within `cooler_command_seconds`; the wait for the temperature is the sequence's, bounded by `cooling_wait_seconds` (ADR 0040, ADR 0098). A reading that is `Busy` is not settled, even with a last value inside the tolerance, so an exposure waits for the driver's `Ok`. Known limit, measured on this camera on 2027-01-01 (#38): a driver that has lost its camera (USB cable pulled and put back) went on reporting `CONNECTION` on, the cooler on and the old temperature for 13 minutes, and answered a new target `Ok` within 4 ms from that stale reading while the camera was not cooling. The cooler command ends Done then too, and nothing at the level of the command can tell that answer from a true one; the exposure's Alert stopped the session.
- **Order.** With fast exposure off, the driver sends the image before setting `Ok` (end of `ExposureCompletePrivate`). Postvorta must accept either order, and `Ok` alone never means a frame was saved.
- **ZWO retries.** [`asi_base.cpp`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_base.cpp) retries some failed exposures and can attempt a USB reset. The [reset helper](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/usb_utils.cpp) uses Linux `/sys` paths and I saw no macOS equivalent.

### How a client learns a device disconnected

1. **The TCP connection closes or errors.** Every property is now unknown.
2. **`delProperty` without a name.** `indiserver` sends it when a driver dies, then may restart the driver ([`DvrInfo.cpp` at v2.2.6](https://raw.githubusercontent.com/indilib/indi/v2.2.6/indiserver/DvrInfo.cpp); the default limit at v2.2.6 is 10 restarts, [`Constants.hpp`](https://raw.githubusercontent.com/indilib/indi/v2.2.6/indiserver/Constants.hpp)). The ZWO camera driver also sends it when its hot-plug logic removes a camera ([`destroyDevice`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_ccd_hotplug_handler.cpp), [`deleteProperty`](https://github.com/indilib/indi/blob/master/libs/indibase/defaultdevice.cpp); hot-plug checks start at a 1 s interval, [`asi_ccd.cpp`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_ccd.cpp)).
3. **`CONNECTION` changes** to not connected.
4. **`Alert`** on an operation. This is a failure report, not proof of a disconnect.

The 1.7 spec defines no heartbeat. A hung driver or a pulled cable may produce none of these signals, so deadlines are the backstop. After reconnecting, Postvorta sends `getProperties`, rebuilds its state from scratch and replays no `new*` command. A device that reappears is verified again before use, and a mount waits for the operator.

## Image data

### Encoding and compression

- Over TCP, BLOB content is base64 (spec). `oneBLOB` carries `name`, `size` (decoded, uncompressed bytes) and `format` (a suffix such as `.fits`).
- The driver writes base64 in 72-character lines and adds `enclen` ([`indiuserio.c`](https://github.com/indilib/indi/blob/master/libs/indicore/indiuserio.c)). Another server path drops `enclen` and adds no line breaks ([`SerializedMsgWithoutSharedBuffer.cpp`](https://github.com/indilib/indi/blob/master/indiserver/SerializedMsgWithoutSharedBuffer.cpp)). The parser must require neither.
- Shared-memory transfer is off by default on Apple ([`CMakeLists.txt`](https://github.com/indilib/indi/blob/master/CMakeLists.txt)). Whether a given macOS package changes this is not verified.
- `CCD_TRANSFER_FORMAT` selects FITS (default), native or XISF. `UPLOAD_MODE` defaults to client ([`indiccd.cpp`](https://github.com/indilib/indi/blob/master/libs/indibase/indiccd.cpp)).
- `CCD_COMPRESSION` is off by default. When on, FITS is tile-compressed with fpack (`.fits.fz`), not the `.z` zlib form the spec describes. Keep it off on loopback.

### Subscribing

Blobs are off until the client sends `enableBLOB`, for a device or one property ([`ClInfo.cpp`](https://github.com/indilib/indi/blob/master/indiserver/ClInfo.cpp)). Use two connections:

- **Control:** leaves the default `Never`.
- **Image:** `getProperties`, then `<enableBLOB device="…imaging camera…" name="CCD1">Only</enableBLOB>`.

Control updates then never queue behind a frame. The two streams have no ordering between them.

**The image connection gets more than images.** In the v2.2.6 source ([`ClInfo.cpp`](https://github.com/indilib/indi/blob/v2.2.6/indiserver/ClInfo.cpp)), an `enableBLOB` with a property name sets that property's mode and leaves the connection's at `Never`, and only a connection-wide `Only` withholds other messages. So the camera's other definitions, updates and deletions, and other clients' `new*` commands to it, reach the image connection too, `Only` notwithstanding. The reader reads and drops them. [ADR 0005](adr/0005-stream-image-data.md) stands: `CCD1` is still the only BLOB enabled, and the control connection still carries none. Not run against a server.

**Knowing the subscription took effect.** The two connections have no ordering, so an exposure sent on one could be answered before the server has read the `enableBLOB` on the other. The server answers a client's `pingRequest` itself with a `pingReply`, handling a client's messages in the order read (same file). The image connection sends one after `enableBLOB` and counts as open only once the reply arrives. Not run against a server.

### Backpressure

`indiserver` shuts down a client whose queue exceeds the limit ([`ClInfo.cpp`](https://github.com/indilib/indi/blob/master/indiserver/ClInfo.cpp)), by default 128 × 1024 × 1024 bytes, set with `-m` in MB ([`Constants.hpp`](https://github.com/indilib/indi/blob/master/indiserver/Constants.hpp)). The gentler `-d` drop applies only to formats containing `stream`. The image reader must drain the socket without waiting on anything else.

### Cost of one 16-megapixel frame

The ASI1600MM is 4656×3520 with a 12-bit or 10-bit ADC ([ZWO manual, hosted by a third party](https://www.manualslib.com/manual/1246040/Zwo-Asi1600mm.html?page=7)). These figures are arithmetic, not measurements, and assume a two-block FITS header and 16-bit transfer:

| Item | Bytes |
| --- | --- |
| Pixels (16,389,120 × 2) | 32,778,240 |
| FITS file | 32,785,920 |
| Base64 | 43,714,560 |
| Base64 with 72-column newlines | 44,321,707 |

- **Driver:** the code allocates a sensor buffer (about 32.8 MB), an in-memory FITS file (about 32.8 MB) and a base64 buffer (about 43.7 MB). That all three are live together on macOS (about 110 MB) is my inference.
- **Server:** holds the queued message, per slow client possibly more. Its exact copy count was not verified.
- **Client, buffered:** base64 text plus decoded file, about 77 MB.
- **Client, streamed:** fixed buffers only.
- **Time:** not measured. See [B11](#bench-checks).

### Streaming

Yes. `name`, `size` and `format` precede the content, and base64 contains no XML markup. The reader can decode in chunks, skipping whitespace. The delivered header stays in memory and is never written to disk; the temporary file receives a rebuilt header and then the data ([ADR 0019](adr/0019-core-builds-fits-files.md), [docs/05-fits.md](05-fits.md#rebuilding-the-header-while-the-image-streams-in)). This also covers an interrupted transfer. It accepts the frame only if the element closes properly, the decoded length equals `size` and the FITS validates. A truncated transfer is never committed. An XML library that returns a whole text node at once would defeat this. quick-xml 0.42.0 does: it gathers text until the next `<` or `&`. So the image connection splits the stream into tags and character data itself (`crates/indi/src/image/`) and uses quick-xml only to read one tag. It limits a single tag to 64 KiB, the client's own figure, and no element or content: the image is bounded by its `size`, and everything else is dropped as it arrives.

### Privacy note for `docs/05-fits.md`

The driver writes `SITELAT` and `SITELONG` into FITS headers when it has them from the mount it snoops ([`indiccd.cpp`](https://github.com/indilib/indi/blob/master/libs/indibase/indiccd.cpp), `addFITSKeywords`, `ISSnoopDevice`). The charter forbids writing site coordinates without the operator's choice, so saving the driver's bytes unchanged is not enough. **Decided on issue #2:** the committed file has them removed unless the operator opts in. **Decided on issue #6:** the alpha has no opt-in. [docs/05-fits.md](05-fits.md) gives the header rewrite and validation. Whether the headers also carry serial numbers was not checked.

## Device identity

### Names

- A camera is `ZWO CCD <model>`; a second device with the same name gets ` 1`, then ` 2`, in the order the driver creates them ([`asi_ccd_hotplug_handler.cpp`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_ccd_hotplug_handler.cpp)).
- A filter wheel is `ZWO <wheel name>` with the same suffix rule ([`asi_wheel_hotplug_handler.cpp`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_wheel_hotplug_handler.cpp)).
- So with two cameras of one model, which gets the suffix depends on enumeration order. Do not treat it as stable.
- The SDK's `CameraID` is an index-like handle that starts from 0 ([`ASICamera2.h`](https://github.com/indilib/indi-3rdparty/blob/master/libasi/ASICamera2.h)). The driver uses it to detect new cameras. It is not identity.

### Serial number

- When it creates a camera device, the driver opens the camera, calls `ASIGetSerialNumber`, closes it, and formats 8 bytes as hex. Any failure silently yields an empty string.
- A non-empty serial appears as property `Serial Number`, element `SN`, read-only. It is defined on connect and removed on disconnect ([`asi_base.cpp`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_base.cpp)). The wheel does the same ([`asi_wheel.cpp`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_wheel.cpp)).
- The SDK also has `ASIGetID`/`ASISetID`, for USB 3.0 cameras only ([`ASICamera2.h`](https://github.com/indilib/indi-3rdparty/blob/master/libasi/ASICamera2.h)). I did not see the driver use them.
- Whether the reference ASI120MM returns a serial is **unknown**. A [ZWO forum thread](https://bbs.zwoastro.com/d/9820-asigetserialnumber) is a lead that some older cameras do not; the page did not load for me beyond a search excerpt.
- Survival across a server restart, another USB port and a reconnect is expected because the value is read from the camera, but is **not checked on hardware**.

### Nicknames

The driver can rename a device by nickname, keyed by serial, stored in `~/.indi/Nicknames.xml`. It takes effect after a restart. There is no uniqueness check ([`defaultdevice.cpp`](https://github.com/indilib/indi/blob/master/libs/indibase/defaultdevice.cpp)), so two devices could be given one name. Postvorta does not set nicknames and does not rely on them for identity.

### Roles

The operator assigns the camera and filter wheel roles to a device name plus its serial, where one is published. See [ADR 0004](adr/0004-device-identity-and-roles.md). The serial is private: it stays in local configuration and never appears in logs, FITS headers or fixtures. The mount role is assigned a device name only, and a configuration with `mount.serial` is refused ([ADR 0089](adr/0089-identify-the-mount-by-its-device-name-only.md)). What identifies the mount itself is not settled here and is not verified.

### How Postvorta checks a role

For the camera and filter wheel roles, from source reading at v2.2.6, not run against a driver:

- **Kind.** `DRIVER_INFO.DRIVER_INTERFACE` must carry the camera or filter bit and not the telescope bit ([`basedevice.h`](https://github.com/indilib/indi/blob/v2.2.6/libs/indidevice/basedevice.h)), so that a mount named by mistake is never connected or disconnected.
- **When the serial has arrived.** The driver answers `CONNECTION` with `Ok` first and defines the connected device's properties after it ([`defaultdevice.cpp`](https://github.com/indilib/indi/blob/v2.2.6/libs/indibase/defaultdevice.cpp)). It handles one message at a time ([`indidrivermain.c`](https://github.com/indilib/indi/blob/v2.2.6/libs/indibase/indidrivermain.c)), so the client then sends `getProperties` for the device, and once `CONNECTION` is defined again, a `Serial Number` that is not there was not published.
- **Model.** The model is the device name without a trailing number (see "Names"). A nickname hides the model, so two cameras of one model are not detected if either has one.
- **Device list.** The protocol does not say when it is complete. The check looks before connecting and again afterwards.

A device that publishes a serial when none was assigned to the role is a mismatch: the assignment records the serial where one is published.

## PHD2 and the INDI server

### What each process opens

- **INDI ZWO driver:** makes a device for every ZWO camera. It opens each new one briefly for the serial, and holds one open only after `CONNECTION` is set to connect ([hot-plug handler](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_ccd_hotplug_handler.cpp), [`asi_base.cpp`](https://github.com/indilib/indi-3rdparty/blob/master/indi-asi/asi_base.cpp)). I saw no auto-connect in the base driver; any INDI client can still connect it.
- **PHD2, own ZWO support:** lists cameras without opening them and opens only the selected one. It selects by `CameraID` and model name, falling back to the first camera with that name. I saw no use of the serial ([`cam_zwo.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/master/src/cam_zwo.cpp)). Two cameras of one model can therefore be confused.
- **PHD2 through INDI:** is another client. It picks the device by name, connects it and asks for its images. Its `Disconnect` leaves the server connection closed but I saw no device disconnect ([`cam_indi.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/master/src/cam_indi.cpp)). Only the INDI driver opens the camera.

### The risk with native PHD2

If the INDI driver starts, restarts or sees what it takes to be a new `CameraID` while PHD2 holds the guide camera, it calls open and close on that camera from a second process. The SDK header says open "will not affect the camera which is capturing", without saying whether that holds across processes. I could not verify what happens on macOS: PHD2 could be disturbed, or the driver could fail to read the serial and publish none.

### Rule for the alpha

1. PHD2 uses its own ZWO support, as the owner of the guide camera.
2. Postvorta never connects the guide camera in INDI and subscribes to blobs only for the imaging camera.
3. Start order: INDI server, wait for its devices, then PHD2 connects.
4. After an INDI driver restart or a camera hot-plug during a session, the sequence pauses and tells the operator to check guiding.
5. No two connected cameras of the same model.

**Decided on issue #2:** this rule stands. Two connected cameras of the same model are unsupported even when their serials differ. A camera or filter wheel that publishes no serial is used by name only when no other connected device is of the same model, with a warning; a serial that was there when assigned and is now missing is always a stop. The decision is revisited if the sharing check ([B10](#bench-checks)) fails.

If [B10](#bench-checks) fails, the alternative is PHD2 through INDI: one process opens both cameras, but one driver failure then takes both.

## Bench checks

All are **not checked on hardware**. Each is a proposed issue with the `bench` label. Record no serial numbers, coordinates or names: for serial numbers write "same", "different" or "absent".

For B8 to B12, use INDI's `indi_getprop` and `indi_setprop` tools ([documented here](https://www.indilib.org/develop/developer-manual/104-indi-protocol.html)), and record INDI, `indi-asi` and PHD2 versions and the macOS version each time.

**B1. `bench`: Build INDI v2.2.6 on the Apple silicon Mac and start the three drivers**
1. Build with `scripts/build-indi.sh` (see [Building](#building)). Start the `indiserver` command above with nothing plugged in.
2. For the core test results, which the script does not produce: in a separate empty directory, run `scripts/indi-core-build.sh` and then `scripts/indi-core-test.sh` from the script's `indi` checkout, by their full paths. Upstream's build script also needs `qt@5`. Install nothing from this build.
3. Record: macOS version, the versions the script prints, any extra steps or errors, core test results, whether each driver starts, and `file` output for each driver binary (arm64).

**B2. `bench`: Confirm what `indiserver` listens on**
1. With `indiserver` running, run `lsof -nP -iTCP:7624 -sTCP:LISTEN`. Try connecting from a second device.
2. Rebuild core with `-DSSH_TUNNEL` and repeat. `scripts/build-indi.sh` always sets the flag, so build the copy without it by hand.
3. Record both listen addresses, both connection results and how the flag was passed.

**B3. `bench`: EQ6-R Pro USB connection on macOS**

Safety: the mount at home position, balanced, clear of obstructions, with the power switch in reach. Whether connecting the driver moves the mount or changes tracking is not confirmed. Issue no motion command.
1. Note which ports the mount has. Before installing any driver, plug in USB and record the vendor and product IDs (System Information, USB) and any new `/dev/cu.*` entry.
2. Only if no port appears, install Prolific's driver and repeat.
3. Connect `indi_eqmod_telescope` at 115200. Record success, the reported state and any movement.
4. Unplug and replug, then try another USB port. Record the port name each time and what the driver reports on disconnect.

**B4. `bench`: ZWO cameras and filter wheel on the Mac**
1. Record the filter wheel and color camera models.
2. Connect each camera and the wheel. Take 100 full-frame 16-bit exposures on each camera with cooling on where fitted; move through every filter 20 times.
3. Record failures, hangs, timeouts, the cooling readback and behavior after replugging.

**B5. `bench`: Identify and test the ASI120MM**
1. Record the exact model, USB generation (connector and label) and USB product ID. Do not flash firmware.
2. Connect it to the Mac directly and through the hub used at the mount, first with `indi_asi_ccd`, then with PHD2's native ZWO support (not both at once).
3. Loop 2-second exposures for 2 hours in each. Record dropped frames, timeouts and disconnects.
4. Record whether it has an ST4 port.

**B6. `bench`: Check the KStars 3.8.6 Apple silicon DMG**
1. Search the app bundle for `indiserver`, `indi_eqmod_telescope`, `indi_asi_ccd` and `indi_asi_wheel`.
2. Record which exist, their versions and architecture, and whether they start. No hardware needed for this part.

**B7. `bench`: Fallback computer (only if B1, B3, B4 or B5 fails)**
1. Install Astroberry OS on a Pi 4 or 5. Record INDI and PHD2 versions.
2. Repeat B2 to B5 there, with B3's safety conditions.
3. Transfer 100 full frames to the Mac over the intended network and through the SSH tunnel. Record time per frame and failures.
4. Pull the network cable during an exposure and, separately, during guiding. Record what continues and what each side reports.

**B8. `bench`: ZWO serial numbers and device names** (ASI1600MM Pro, ASI120MM, color camera, filter wheel)
- Start the server with all devices attached. Record each device name.
- Connect each in turn and read `Serial Number.SN`. Record present or absent, and the models, including the wheel and color camera.
- Repeat after: disconnect and reconnect; server restart; replug into another port; power cycle; a different plug-in order. Record whether name and serial are the same.
- If two same-model cameras are available, record how the suffixes move with plug order.

**B9. `bench`: Device loss signals** (camera, wheel, mount with tracking off and the telescope clear of obstructions)
- Capture the raw INDI stream.
- Pull each device's USB cable while idle, then (camera) during an exposure and (wheel) during a move. Replug.
- Separately, kill each driver process, then the server.
- Record which of `delProperty`, `CONNECTION`, `Alert`, `message` or nothing appears, and after how long. Record whether devices return connected or disconnected.

**B10. `bench`: PHD2 native and INDI sharing** (ASI120MM, ASI1600MM Pro; mount not required to move)
- (a) INDI first, then PHD2 looping on the guide camera while imaging exposures run for 30 minutes.
- (b) With PHD2 looping: restart the INDI server; kill `indi_asi_ccd`; unplug and replug the imaging camera and the wheel.
- (c) PHD2 first, then INDI.
- (d) With PHD2 holding the guide camera, set that camera to connect in INDI.
- Record PHD2 errors or dropped frames, INDI log errors, and whether each serial is still published.

**B11. `bench`: Full-frame transfer cost** (ASI1600MM Pro)
- RAW16, full frame, unbinned, compression off. Take 20 short exposures.
- With a raw client, record bytes per `setBLOBVector`, whether `enclen` and newlines appear, time from the end of exposure to the first and last byte, and peak memory of `indiserver` and the driver.
- Stop reading the image socket and record after how many frames the server disconnects it.

**B12. `bench`: Exposure timing and failure** (ASI1600MM Pro)
- Run 1 s and 300 s exposures. Record the order of `CCD1` and `CCD_EXPOSURE Ok`, and the delay after nominal duration.
- Abort one, and pull the cable during one. Record states, any driver retry or reset, and messages.
- Inspect saved headers for site and serial keywords. Report only which keyword names are present.

## Not verified

- That the build sequence or `scripts/build-indi.sh` works on a user's Mac, or on the current macOS release.
- That any of the three drivers works with this rig on Apple silicon.
- Whether the KStars 3.8.6 arm64 DMG includes the ZWO drivers, or any 3.8.x DMG includes EQMod. The KStars license was not checked.
- Whether macOS has a built-in driver for either Prolific chip, and whether Prolific's driver supports Apple silicon on the current macOS or the `23d3` chip.
- Which USB chip and ports the maintainer's mount has.
- The official EQ6-R Pro manual's statement on USB and baud rate. The INDI EQMod documentation page could not be fetched.
- Any primary source for ASI120MM-S failures or firmware history on macOS. The ZWO ASI120 manual could not be read.
- Unconfirmed lead, no source: the original ASI120MM/MC may be not very compatible with macOS or Linux, and unsupported by ASIAIR.
- Unconfirmed lead, no source: the dedicated firmware tool and files for the original USB 2 model may be hard to find, and some cameras may have stopped working after flashing.
- What the EQMod driver does when restarted.
- Astroberry's current release and package versions, and its behavior with this rig.
- Hardware behavior of every kind above.
- Whether the installed packages match the `master` source read here.
- The hot-plug manager's code that compares known and discovered cameras: I did not find the file. Only the ZWO handler was read.
- Whether the filter wheel and focuser drivers send `delProperty` on unplug.
- Whether newer INDI adds elements beyond protocol 1.7 (the client ignores unknown ones either way).
- How many copies of a frame `indiserver` holds, and any measured time.
- Whether the ASI120MM or the color camera returns a serial.
- What a second process opening a camera does on macOS.
- Whether PHD2's macOS build offers the INDI camera, and PHD2's latest release.
- EQMod device naming, serial port stability and behavior on unplug (see `docs/02-mount.md`).
- Whether connecting a device applies saved settings such as cooling.
- `FILTER_SLOT` behavior during an ordinary move: only its calibration `Busy` and failure `Alert` were read.
