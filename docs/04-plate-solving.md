# 04. Plate solving

Projects checked on 2026-12-05.

## TL;DR

Postvorta runs `astap_cli` as a separate program. It finds it at a configured path, checks it and its star database at startup, bounds every run with its own timer, and reads the result from the `.ini` file. A failed solve gets one wider retry; after that Postvorta stops and asks. See ADRs [0022](adr/0022-astap-as-the-plate-solver.md) and [0023](adr/0023-behavior-on-a-failed-solve.md).

| Project | State on 2026-12-05 | License |
| --- | --- | --- |
| ASTAP | GUI v2026.11.29, latest news 2026-11-29; command-line builds listed as v2026.11.01 ([page](https://www.hnsky.org/astap.htm)); Apple silicon command-line zip dated 2026-11-12 ([files](https://sourceforge.net/projects/astap-program/files/macOS%20installer/)); unofficial source mirror last committed 2026-11-23 ([commits](https://api.github.com/repos/CanardConfit/ASTAP/commits?per_page=3)) | MPL-2.0 ([project page](https://sourceforge.net/projects/astap-program/)) |
| astrometry.net | Release 0.97, 2024-12-02 ([release](https://api.github.com/repos/dstndstn/astrometry.net/releases/latest)); last commit 2026-12-05 ([commits](https://api.github.com/repos/dstndstn/astrometry.net/commits?per_page=1)) | GPL-3.0-or-later as a whole ([LICENSE](https://github.com/dstndstn/astrometry.net/blob/main/LICENSE)) |

Source references below are to the [mirror](https://github.com/CanardConfit/ASTAP) of ASTAP's code, which declares version 2026.11.01:

- [`astap_command_line.lpr`](https://github.com/CanardConfit/ASTAP/blob/main/command-line_version/astap_command_line.lpr) ("main")
- [`unit_command_line_solving.pas`](https://github.com/CanardConfit/ASTAP/blob/main/command-line_version/unit_command_line_solving.pas) ("solving")
- [`unit_command_line_general.pas`](https://github.com/CanardConfit/ASTAP/blob/main/command-line_version/unit_command_line_general.pas) ("general")
- [`unit_command_line_star_database.pas`](https://github.com/CanardConfit/ASTAP/blob/main/command-line_version/unit_command_line_star_database.pas) ("database")

## 1. The command line

### Inputs

Options are from the [documentation](https://www.hnsky.org/astap.htm) (command line usage) and the help text in main.

| Option | Meaning | Postvorta |
| --- | --- | --- |
| `-f <file>` | Image: FITS, TIFF, PNG, JPEG and others | The committed FITS frame |
| `-fov <deg>` | Image **height** in degrees; `0` is auto | Always, from configuration |
| `-ra <hours>` | Start right ascension, in hours | Whenever a hint is known |
| `-spd <deg>` | Start south pole distance, Dec + 90 | Together with `-ra` |
| `-r <deg>` | Radius of the square search pattern | Always |
| `-d <dir>` | Star database directory | Always |
| `-D <name>` | Database, for example `d50` | Always |
| `-o <base>` | Base name of the output files | Always, in a new scratch directory |
| `-check y` | Check-pattern filter for raw color images at 1x1 binning | Color camera frames (bench check 4) |
| `-update` | Writes the solution into the input file | **Never**: frames are not modified |
| `-wcs`, `-log` | FITS-conformant `.wcs`; write a `.log` file | Not needed; `-log` optional for diagnosis |
| `-z`, `-s`, `-t`, `-m` | Downsampling, maximum stars, quad tolerance, minimum star size | Defaults |

Details that matter:

- The radius defaults to **180°**, and the other defaults are 500 stars, tolerance 0.007, automatic downsampling and automatic database (general, global variables). Postvorta therefore always passes `-r`.
- Without `-ra`/`-spd`, the position comes from the FITS header (main; general, `load_fits`). With neither, the initial value is 0, 0 (general). Postvorta does not rely on either fallback.
- Without `-fov`, the scale comes from the header when it has one (solving, `fov_specified`). The documentation says auto tries 10° down to 0.3°.
- The documentation asks for a field of view accurate to about 5%, at least 30 stars, round in-focus stars, at least 1280x960 pixels, and an unstretched, not heavily saturated image. It suggests 5 to 10 s exposures for fields over 1° and up to 60 s under 0.5°.
- The field height is `2 * atan(image_height_mm / (2 * focal_length_mm))`, where image height is the pixel rows times the pixel size.

### Outputs

With `-o <dir>/solve`:

- **`solve.ini`** is written on success and on a failed solve (general, `write_ini`).
  - Success: `PLTSOLVD=T`, `CRPIX1/2`, `CRVAL1/2` (degrees), `CDELT1/2`, `CROTA1/2`, `CD1_1` to `CD2_2`, `CMDLINE`, and sometimes `WARNING`.
  - Failure: an empty first line, `PLTSOLVD=F`, `CMDLINE`, and for some causes `ERROR=` (`Not enough stars.`, `Error reading image file.`, `No star database found.`, `Error reading star database.`) and `WARNING`.
- **`solve.wcs`** is written only on success: the FITS header with the solution and no image data (main; documentation). Postvorta does not read it.
- **`solve.log`** only with `-log`.

`CMDLINE` contains file paths. Test fixtures must use neutral relative paths.

The source comments that the `.ini` is written in a single write, so it is complete or absent. The code creates the file and then writes it, so Postvorta still treats an empty or unparsable file as a failure.

### Exit codes

| Code | Documented meaning |
| --- | --- |
| 0 | No errors |
| 1 | No solution |
| 2 | Not enough stars detected |
| 16 | Error reading image file |
| 32 | No star database found |
| 33 | Error reading star database |
| 34 | Error updating input file (only with `-update`) |

**Measured on the reference Mac ([#74](https://github.com/ceebeelabs/postvorta/issues/74)):** in every failure case the bench check ran and ASTAP itself reported an exit code for (the cases listed under "Confirm ASTAP's exit codes and output files" below, except the search killed with `kill -9`, which ASTAP does not report on), ASTAP exited 1, whatever the cause, so the table above did not hold for 2, 16, 32 and 33 there. Do not use the exit code to tell those causes apart. A failure of `-update` (documented as 34) is not among the cases run and is unmeasured. The `.ini` is written first and its `ERROR=` line keeps the cause.

**`-D` naming a database that is not installed does not fail.** ASTAP solves with another database and prints no warning, so a solve under `-D d80` does not show that D80 was used. Check which databases are installed, as in section 3.

Two further cases, read from the source and not run: the help branch (`-h`, or no arguments) assigns no exit code, and so does a call without `-f`. Exit code 0 alone is therefore not proof of a solve.

Postvorta's rule:

- **Solved:** exit 0, the `.ini` exists in this attempt's new directory, `PLTSOLVD=T`, and `CRVAL1/2` and `CDELT2` parse as finite, in-range numbers.
- **Anything else is not solved.** The cause comes from `ERROR=`, with the exit code recorded beside it.
- Any `WARNING` is shown to the operator. ASTAP warns, for instance, when the solved scale differs by more than 5% from the requested field of view (solving).

### Time limit

The source says "The search has no time outs" (solving, `solve_image` header comment). No time limit option appears in the help text. Postvorta enforces its own:

1. Start the process with stdout and stderr captured and drained, so a full pipe cannot stall it.
2. At the limit, or when the operator cancels, kill the process and wait for it to exit.
3. Ignore any files it left. An attempt stopped at the limit is **timed out**. An attempt the operator canceled is **canceled**, a separate outcome that is never treated as a timeout (section 6).

Each attempt gets a new scratch directory, so a stale or orphaned result can never be read as the current one. The solver runs beside capture and never waits on a client.

The search is multithreaded; `-threads` or `ASTAP_THREADS` limits it, and the default is the number of physical cores (main, help text).

## 2. Epoch and frame of the answer

- `CRVAL1/2` are the RA and Dec of the reference pixel, in degrees. The source comments them as J2000 (general, `write_ini`).
- The reference pixel is the image center (solving: `crpix1:=centerX+1`).
- The header written by ASTAP says `EQUINOX = 2000.0`, with the comment that the database is in 2000 (solving). The [documentation](https://www.hnsky.org/astap.htm) says catalog coordinates are J2000.
- Solutions are not corrected for optical distortion, refraction or proper motion (documentation).
- I found no `RADESYS` keyword, and no statement of the epoch to which the databases' star positions were propagated. Postvorta treats the answer as **J2000 equatorial** and claims nothing finer than that.

Converting between J2000 and the mount's frame belongs to [part C](02-mount.md). The position hint given to ASTAP is converted to J2000 first.

## 3. Star databases

D05, D20, D50, V50 and G05 are extracts of Gaia DR3; the data are free to use with credit to "ESA/Gaia/DPAC" ([acknowledgements](https://github.com/CanardConfit/ASTAP/blob/main/acknowledgement%20of%20databases.txt)). That file's list does not name D80 or W08.

Field of view ranges are from the [macOS installer readme](https://sourceforge.net/projects/astap-program/files/macOS%20installer/readme.txt/download) (dated 2025-08-17). Sizes are the `.pkg` download sizes on the [database file list](https://sourceforge.net/projects/astap-program/files/star_databases/); installed sizes were not checked.

| Database | Field height | `.pkg` size |
| --- | --- | --- |
| D80 | 0.15° to 6° | 1.3 GB |
| D50 | 0.2° to 6° | 936 MB |
| D20 | 0.3° to 6° | 435 MB |
| D05 | 0.6° to 6° | 137 MB |
| G05 | 3° to 20° | 136 MB |
| W08 | over 20° | 333 kB |

The documentation gives densities of 500, 2000, 5000 and 8000 stars per square degree for this family, and states 5000 for D50. V50 is a photometry database for which I found no field range, so Postvorta does not select it.

**Which one:** install **D50** for a field of 0.2° to 6°. Use D80 from 0.15° to 0.2°, or if solves in a sparse or narrow field within its range, 0.15° to 6°, fail. No suitable database is identified here for a field below 0.15°.

The reference rig images with an Explore Scientific ED102 CF and a Starfield 0.8x reducer: 714 mm native (102 mm, f/7), about 571 mm reduced. With the ASI1600MM Pro's 17.7 x 13.4 mm sensor that is a field of about 1.78° x 1.34° at about 1.37 arcsec per pixel. These are the maintainer's nominal figures, not measured. The field height is inside D50's range, so D50 is the recommendation for this rig. The database bench check records the solved focal length.

**Installing on macOS:** download the database `.pkg` and open it with a right-click, or allow it under System Settings → Privacy & Security. It installs to `/usr/local/opt/astap/` ([documentation](https://www.hnsky.org/astap.htm)), which is also where the command-line source looks on macOS (main).

### Startup check

`-D` is only a preference: if the named database is missing, ASTAP silently falls back to automatic selection (database, `select_star_database`). Its presence test looks at one file, `<name>_0101.<ext>`. Postvorta checks for itself:

1. **Binary.** The configured path exists. Running it with `-h`, under a time limit, prints `ASTAP astrometric solver version CLI-<version>` (main). A binary that does not identify itself as the command-line build this way is reported as unsupported. Record the version, and warn if it differs from the version this document was written against.
2. **Field of view.** It is configured, or computable from configured focal length and the camera's reported pixel size and height. If not, say which value is missing.
3. **Database.** In the configured directory, pick the first of D80, D50, D20, D05, G05, W08 whose range contains the field height and whose files are complete. A configured database name overrides the order but not the checks.
4. **Completeness.** `.1476` databases have 1476 area files, `.290` databases (G05) have 290 (database, `filenames1476`, `filenames290`). W08 is `w08_0101.001`. File names are `<name>_<area>.<ext>`.

A failure produces a message naming the path searched, the field height and the databases that would suit it. Presence of the files does not prove they are readable or uncorrupted; only a solve does.

If there is no usable solver or database, the core still starts, so that saved frames and their reconciliation stay visible. It shows the reason and refuses to start any step that needs a solve.

## 4. Installing and running on macOS with Apple silicon

- **Build to use:** `astap_command-line_version_macOS_M1.zip` from the [macOS installer folder](https://sourceforge.net/projects/astap-program/files/macOS%20installer/). The command-line build only solves.
- **Signing:** the download table says "code signing required!". For the GUI app the page gives `codesign --force -s - /Applications/ASTAP.app/Contents/MacOS/astap`. The same ad hoc signing applied to the command-line binary is `codesign --force -s - <path to binary>` (my adaptation; bench check 1). **Measured ([#73](https://github.com/ceebeelabs/postvorta/issues/73)):** Gatekeeper blocks the downloaded `astap_cli`. Clear the quarantine mark with `xattr -d com.apple.quarantine <path to binary>`. Ad hoc signing alone does not unblock it.
- **Where it lives:** I found no standard install location for the zip. Postvorta takes a configured path, with `/usr/local/bin/astap_cli` as its own default. It does not search `PATH`. The binary's name inside the zip is to be confirmed (bench check 1).
- **GUI app:** `astap_M1.pkg` installs `/Applications/ASTAP.app`. The alpha supports and tests only `astap_cli`, not the GUI application's binary.
- **Without a display:** the command-line program's `uses` clause has only `Classes, SysUtils, CustApp` and its own solving units, with no GUI toolkit (main). That indicates a console program, but it has not been run on a Mac without a graphical session (bench check 1).

## 5. License

- ASTAP is published under **MPL-2.0** ([project page](https://sourceforge.net/projects/astap-program/); header of main). A [Debian copyright file](https://sources.debian.org/copyright/license/astap/2024.05.01-1) for the 2024.05.01 release lists two exceptions, `unit_dss.pas` (LGPL-3+) and `unit_ephemerides.pas` (GPL-2+); neither appears in the mirror's `command-line_version/` directory.
- Using MPL software creates no obligations; they arise on distribution ([Mozilla MPL FAQ](https://www.mozilla.org/en-US/MPL/2.0/FAQ/)).
- Postvorta runs ASTAP as a separate program, and neither links nor ships it or its databases. On that basis ASTAP's license places no condition on Postvorta's MIT OR Apache-2.0 license. This is an engineering reading, not legal advice.
- Bundling the binary or a database later would be a new decision with its own ADR. The documentation should credit ESA/Gaia/DPAC.

## 6. When a solve fails

Solving moves nothing, so repeating a solve of the same frame is safe. A failed solve never leads to a slew or a sync.

| Outcome | What Postvorta does |
| --- | --- |
| No solution (attempt 1) | Retry the same frame once with the wider radius. |
| Timed out (attempt 1) | Same as above, with the longer limit. |
| No solution or timeout (attempt 2) | Stop and ask. |
| Canceled by the operator (any attempt, including a blind solve) | Discard any result, start no retry, and stop the step that asked for the solve. |
| Not enough stars | Stop and ask. A wider search does not add stars. |
| No or unreadable database, unreadable image, binary will not start, unexpected output | Stop and report. No retry. |
| No trustworthy position hint | Say so and stop. A blind solve runs only if the operator asks. |

Defaults, all configurable. **They are choices, not measurements** (bench check 4):

| Attempt | Radius | Time limit |
| --- | --- | --- |
| 1 | 10° | 60 s |
| 2 | 30° (the documentation calls about 30° typical) | 180 s |
| Operator's blind solve | 180° | 300 s, cancelable |

The documentation notes that a 30° search can take a few minutes, so the second limit may need raising.

On stopping, the operator sees the cause, the frame, the hint, radius, database and field height used, and can retry, take a new solve exposure, run a blind solve or end the step. Continuing without centering is not automatic.

## 7. Alternatives, and why they wait

**astrometry.net run locally** (`solve-field`):

- It needs separately downloaded index files ([README](https://github.com/dstndstn/astrometry.net/blob/main/README.md)).
- A [Homebrew formula](https://formulae.brew.sh/formula/astrometry-net) exists with Apple silicon bottles, version 0.97, and several dependencies including Python and NumPy.
- The whole work is GPL-3.0-or-later (upstream README). Homebrew labels the formula BSD-3-Clause; follow upstream. Running it as a separate program would link nothing.
- It waits because the charter names ASTAP and one solver is enough for the alpha. Revisit if ASTAP fails on the reference rig's frames or stops being maintained.

The online astrometry.net service was not examined; a supervised session should not depend on the network.

## Bench checks

All need the reference Mac. Checks 1 and 2 have been run in part: the quarantine result of check 1 ([#73](https://github.com/ceebeelabs/postvorta/issues/73)) and the exit codes and the `-D` behavior of check 2 ([#74](https://github.com/ceebeelabs/postvorta/issues/74)) are measured and recorded in sections 1 and 4. The rest of their steps and checks 3 to 5 have not been run. They are filed as issues with the label `bench`, and "bench check N" above counts them in this order: 1 is [#73](https://github.com/ceebeelabs/postvorta/issues/73), 2 is [#74](https://github.com/ceebeelabs/postvorta/issues/74), 3 is [#75](https://github.com/ceebeelabs/postvorta/issues/75), 4 is [#76](https://github.com/ceebeelabs/postvorta/issues/76), 5 is [#77](https://github.com/ceebeelabs/postvorta/issues/77).

### `bench`: Install and run astap_cli on Apple silicon

Steps:

1. Download the Apple silicon command-line zip and unzip it into an empty directory.
2. Try `<binary> -h` before signing. Then sign with `codesign --force -s - <binary>` and try again.
3. Move it to `/usr/local/bin/` and run `<binary> -h`; run `echo $?`.
4. Run it from an SSH session with no user logged in graphically.

Record: the binary's name, `file` output, the version line, each exit code, any Gatekeeper or quarantine message and what cleared it, and whether it ran over SSH.

### `bench`: Confirm ASTAP's exit codes and output files

Uses copies of FITS images, no equipment. Remove site and serial headers before sharing anything.

Run each into a new directory with `-o <dir>/solve`:

1. A solvable image.
2. A solvable image with a wrong position and `-r 2`.
3. A frame with no stars.
4. `-f` naming a text file.
5. `-d` naming an empty directory.
6. A directory holding only `d50_0101.1476`.
7. `-D d80` with only D50 installed.
8. A long search killed with `kill -9`.

Record: exit code, the files created, the `.ini` contents (paths removed), the input file's checksum before and after, and whether any process remains.

### `bench`: Install a star database and record its layout

Steps: install the D50 `.pkg`; list `/usr/local/opt/astap/`; count `d50_*.1476` files; note installed size, ownership and permissions.

Record: all of the above, the download date, and the solved imaging focal length and resulting field height.

### `bench`: Solve real frames from the reference rig

Equipment: mount, ASI1600MM Pro, color camera, filter wheel, a clear night.

1. Take frames at 2, 5 and 10 s through luminance and one narrowband filter, in a rich field and a sparse field.
2. Solve each with radius 10° and 30°, timing each run.
3. Solve one frame with the field height wrong by 10%, and one with `-r 180`.
4. Repeat with the color camera with and without `-check y`.
5. Note the mount's reported position for each frame.

Record: success, run time, solved position, solved scale, warnings, and the distance between the mount's position and the solution.

### `bench`: Check the frame of the solved position

1. Solve a frame centered on a field with a star of known coordinates.
2. Compare the solved coordinates of a few stars against a J2000 catalog, using ASTAP's solution or Siril.

Record: the offsets in arcseconds, and the offset to the same coordinates precessed to the current date.

## Not verified

- ASTAP's behavior when run, beyond what bench checks 1 and 2 measured (the quarantine block, exit 1 in each failure case run, and `-D` naming a missing database solving with another without a warning). The rest of this document is from documentation and source only.
- The source I read is an unofficial GitHub mirror. I did not open SourceForge's own code repository, and did not confirm that the shipped macOS binaries were built from these files.
- Exit codes and output files in cases beyond those #74 reported, including the help branch and a call without `-f`, which are read from source only.
- The command-line binary's name, location and operation without a display. Its quarantine need is measured (section 4); whether ad hoc signing is needed after clearing it is not recorded.
- The databases' installed sizes and file counts, and D05, D20 and D80 star densities.
- The epoch of the databases' star positions, and ICRS versus FK5.
- Field of view ranges rest on the macOS installer readme. The web page says only that D05, D20, D50 or D80 suit 0.6° or larger. The page's automatic selection order (V50, D50, D20, D05, D80) also differs from the command-line source (D80, D50, V50, D20, D05).
- Solve times, success rates and suitable time limits.
- Behavior with `.fits` files whose headers carry conflicting position or scale values.
- Whether Homebrew or another package manager offers ASTAP on macOS.
