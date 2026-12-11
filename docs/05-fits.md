# FITS output

Charter section F. Sources checked 2026-12-05.

## TL;DR

- **The core builds every file itself.** It takes the pixel bytes and a short allow-list of values from the FITS that INDI delivers, writes a new header, and never saves INDI's file. INDI's header can carry site coordinates.
- **One header set** covers Siril and the common WBPP keywords. Siril's behavior is read from its source and docs. WBPP's is **mostly unconfirmed**.
- **Pixels:** unsigned 16-bit (`BITPIX = 16`, `BZERO = 32768`, `BSCALE = 1`). The data unit is copied byte for byte.
- **Orientation:** keep INDI's row order and write `ROWORDER = 'TOP-DOWN'`. Never flip pixels. Copy `BAYERPAT`, `XBAYROFF` and `YBAYROFF`.
- **Library:** a small writer and reader of our own, with no new dependency.
- **Names:** `<frame-id>.fits`, with the ID repeated in the header, in folders Siril's scripts can use.
- Siril's stock mono script sorts frames by **folder**, not by `IMAGETYP`.

## Good / Better / Best

**Good (alpha), as PR-sized pieces:**

| PR | Content | Size |
| --- | --- | --- |
| 1 | This document and ADRs 0017 to 0021 | S |
| 2 | Header model and writer, with golden-byte tests and a privacy test | M |
| 3 | Reader for the INDI FITS, allow-list and validation rules, with tests against the fake | M |
| 4 | Names and folders, joined to the frame commit from part G | S |
| 5 | Siril check script and CI job | S |

**Better:** pointing keywords (`RA`, `DEC`, `OBJCTRA`, `OBJCTDEC`) once part C settles coordinate frames; `PIERSIDE`; `CHECKSUM` beside `DATASUM`; an independent reader as a dev-dependency.

**Best:** verification with WBPP; an opt-in for site keywords; lossless compression.

## How to read the sources

The FITS standard was read directly. All other web pages and source files were read through a fetch tool that **returns summaries**. So claims about code are paraphrases without line numbers, and the code tasks should re-read the cited files before relying on a detail.

| Project | Version seen | License | Activity |
| --- | --- | --- | --- |
| [FITS standard](https://fits.gsfc.nasa.gov/standard40/fits_standard40aa-le.pdf) | 4.0 (language edit 2018-08-13) | n/a | n/a |
| [INDI](https://github.com/indilib/indi) | release v2.2.6, 2026-12-01 (source read from `master`) | LGPL | released this week |
| [indi-3rdparty](https://github.com/indilib/indi-3rdparty) | release v2.2.6, 2026-12-01 (`master`) | LGPL | released this week |
| [Siril](https://gitlab.com/free-astro/siril) | tag 1.4.5, 2026-10-27 ([tags](https://gitlab.com/api/v4/projects/free-astro%2Fsiril/repository/tags)); source read from `master` | GPL | active |
| [fitsio](https://crates.io/crates/fitsio) | 0.21.10, 2026-04-20 | MIT/Apache-2.0 | last commit 2026-11-16 (a dependency bump) |
| [fitsrs](https://crates.io/crates/fitsrs) | 0.4.1, 2025-10-20 | Apache-2.0 OR MIT | last commit 2026-11-09 |

No GPL or LGPL code is linked or copied.

## 1. Headers that Siril and WBPP read

### Siril

Keyword table and parsing: [`fits_keywords.c`](https://gitlab.com/free-astro/siril/-/raw/master/src/io/fits_keywords.c). Overview: [Siril FITS docs](https://siril.readthedocs.io/en/stable/file-formats/FITS.html).

| Meaning | Keyword Siril saves | Also read | Parsed as |
| --- | --- | --- | --- |
| Frame type | `IMAGETYP` | `FRAMETYP` | string, kept as written |
| Filter | `FILTER` | `FILT-1` | string, kept as written (trimmed) |
| Exposure, s | `EXPTIME` | `EXPOSURE` | float |
| Gain | `GAIN` | | unsigned integer (a decimal is truncated) |
| Offset | `OFFSET` | `BLKLEVEL` | unsigned integer |
| Sensor temperature, °C | `CCD-TEMP` | `CCD_TEMP`, `CCDTEMP`, `TEMPERAT`, `CAMTCCD` | float |
| Set temperature | `SET-TEMP` | | float |
| Binning | `XBINNING`, `YBINNING` | `BINX`, `BINY` | unsigned integer |
| Start time | `DATE-OBS` | `TIME-OBS`, `UT-START`, `MJD-OBS` as fallbacks | date and time |
| Row order | `ROWORDER` | | `TOP-DOWN` or `BOTTOM-UP` |
| Bayer | `BAYERPAT`, `XBAYROFF`, `YBAYROFF` | | string, integers |

What Siril does with them:

- **Grouping is by folder.** [`Mono_Preprocessing.ssf`](https://gitlab.com/free-astro/siril/-/raw/master/scripts/Mono_Preprocessing.ssf) converts whatever is in `biases/`, `flats/`, `darks/` and `lights/`. It does not select by `IMAGETYP` or `FILTER`. It requires Siril 1.3.4, handles one set of folders per run, and names the result from `FILTER` and `LIVETIME`.
- **Path parsing reads headers.** Master libraries can be located with `$KEY:fmt$` patterns; the docs' dark example uses `EXPTIME`, `GAIN`, `OFFSET`, `SET-TEMP` and `XBINNING`, and the flat example `INSTRUME`, `TELESCOP`, `FILTER` and `XBINNING` ([Path parsing](https://siril.readthedocs.io/en/stable/Pathparsing.html)).
- **Calibration** can use `OFFSET` for a synthetic bias and the exposure time for dark optimization ([Calibration](https://siril.readthedocs.io/en/stable/preprocessing/calibration.html)).
- Siril publishes no list of accepted `IMAGETYP` values that I found.

### PixInsight WBPP

I found **no official WBPP documentation** of the keywords or accepted values.

| Claim | Evidence | Strength |
| --- | --- | --- |
| Reads `IMAGETYP`; `FILTER`/`INSFLNAM`; `XBINNING`/`BINNING`/`CCDBINX`; `EXPTIME`/`EXPOSURE`. Filter names only need to match | [2016 forum thread](https://pixinsight.com/forum/index.php?threads/bpp-fits-header-question.9374/), about the older BPP script, by a member not shown as staff | forum lead only |
| WBPP 2.0 added grouping by user-chosen keywords | [Official announcement](https://pixinsight.com/mail/20210216-WBPP-2.0-release/) | primary |
| To separate gains, add `GAIN` as a grouping keyword | [Forum thread](https://pixinsight.com/forum/index.php?threads/adding-darks-of-different-gains-in-wbpp.18972/), with a staff reply; the claim that WBPP has no built-in gain or offset handling is from members | partly staff |
| `ROWORDER` supported since 1.8.8-6, on by default, set in FITS Format Preferences | [Staff replies](https://pixinsight.com/forum/index.php?threads/support-for-fits-tag-roworder.14906/) | staff |
| Accepted `IMAGETYP` values, temperature matching, `XBAYROFF` handling | not confirmed | none |

### The header set

One set for both programs. "INDI" means copied from the delivered file after checking; "core" means the core's own confirmed state or configuration.

| Keyword | Type and format | Source | Rule |
| --- | --- | --- | --- |
| `SIMPLE`, `BITPIX`, `NAXIS`, `NAXIS1`, `NAXIS2` | `T`, `16`, `2`, integers | core | required order ([FITS §4.4.1](https://fits.gsfc.nasa.gov/standard40/fits_standard40aa-le.pdf)) |
| `BZERO`, `BSCALE` | `32768`, `1` | core | §5.2.5, Table 11 |
| `IMAGETYP` | `'Light Frame'`, `'Dark Frame'`, `'Bias Frame'` | core | INDI's own spellings; must agree with INDI's |
| `EXPTIME` | float, seconds | INDI | must agree with the request |
| `DATE-OBS` | `'YYYY-MM-DDThh:mm:ss.sss'`, UTC, no `Z` (§9.1.1) | INDI | required |
| `TIMESYS` | `'UTC'` | core | |
| `FILTER` | operator's slot name | core | lights only; omitted without a wheel; unknown position stops |
| `GAIN`, `OFFSET` | integer | INDI | INDI writes decimals; a non-integral value stops |
| `CCD-TEMP` | float, °C | INDI | omitted if not reported |
| `SET-TEMP` | float, °C | core | only when a cooling target is set |
| `XBINNING`, `YBINNING` | `1` | INDI | anything else stops (binning is out of scope) |
| `XPIXSZ`, `YPIXSZ` | float, µm | INDI | |
| `FOCALLEN` | float, mm | INDI | omitted if absent |
| `ROWORDER` | `'TOP-DOWN'` | INDI | see section 2 |
| `BAYERPAT`, `XBAYROFF`, `YBAYROFF` | string, integers | INDI | color only |
| `INSTRUME` | camera device name | INDI | see section 5 |
| `OBJECT` | target name | core | lights only; INDI does not write it |
| `SWCREATE` | `'Postvorta <version>'` | core | Siril reads it as `PROGRAM` |
| `PVFRAME`, `PVSESSN` | strings | core | stable frame ID and session ID |
| `DATASUM` | string | core | data checksum (§4.4.2.7) |

Strings are printable ASCII, at most 68 characters (§4.2.1). A value that does not fit is refused when it is configured, not truncated. A missing reading is omitted, never defaulted.

Notes:

- `GAIN = 0` is a valid setting I want checked: the Siril summary suggested a zero may be treated as "unset". See "Not verified".
- `DATE-OBS` comes from the INDI server computer's clock, taken when the driver records the exposure ([`indiccdchip.cpp`](https://raw.githubusercontent.com/indilib/indi/master/libs/indibase/indiccdchip.cpp), `setExposureDuration`, `getExposureStartTime`).

## 2. Row order and Bayer pattern

### Facts

- FITS defines the order of array indices (Axis 1 fastest, [§3.3.2](https://fits.gsfc.nasa.gov/standard40/fits_standard40aa-le.pdf)). `ROWORDER` is a community keyword with values `TOP-DOWN` and `BOTTOM-UP` ([Siril docs](https://siril.readthedocs.io/en/stable/file-formats/FITS.html)).
- Siril always reads and displays bottom-up. With `TOP-DOWN` it corrects the Bayer pattern used for demosaicing. The docs say not to use it to flip stored data for stacking or plate solving ([same page](https://siril.readthedocs.io/en/stable/file-formats/FITS.html)).
- Siril's defaults: take the Bayer pattern from the header, take the row order from the header and assume top-down if absent, fallback pattern RGGB, offsets 0 ([`settings.c`](https://gitlab.com/free-astro/siril/-/raw/master/src/core/settings.c)). Users can override these.
- In [`demosaicing.c`](https://gitlab.com/free-astro/siril/-/raw/master/src/algos/demosaicing.c), the vertical correction applies to bottom-up data (and changes nothing when the height is odd). An odd `XBAYROFF` swaps columns; an odd `YBAYROFF` swaps rows.
- INDI's base driver always writes `ROWORDER = 'TOP-DOWN'`, and writes `BAYERPAT`, `XBAYROFF`, `YBAYROFF` when the camera has a Bayer matrix ([`indiccd.cpp`](https://raw.githubusercontent.com/indilib/indi/master/libs/indibase/indiccd.cpp), `addFITSKeywords`).
- The ZWO driver takes the pattern from the camera information. Its flip control does **not** change the pattern, and I saw nothing in it that sets the offsets ([`asi_base.cpp`](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/asi_base.cpp)).

### Rules

1. Store rows in the order received. Write `ROWORDER = 'TOP-DOWN'` only if INDI's file says so; any other value or none stops.
2. Color camera: require `BAYERPAT` (`RGGB`, `BGGR`, `GRBG` or `GBRG`) and both integer offsets. Mono camera: none of the three. A contradiction with the camera's INDI properties stops. A camera is taken as color when it reports `CCD_CFA`, and as mono when, past its role check, it has never reported it: the base driver defines it on connecting only for a camera with a filter array ([`indiccd.cpp` at v2.2.6](https://github.com/indilib/indi/blob/v2.2.6/libs/indibase/indiccd.cpp), `updateProperties`). A `CCD_CFA` that cannot be read, or was deleted, starts no exposure.
3. The camera's horizontal and vertical flip must be reported off. On or unknown stops.
4. In Siril's viewer a top-down frame may look vertically mirrored. That follows from "reads bottom-up" and is not a reason to flip pixels. The stock script mirrors only the final result (`mirrorx -bottomup`).

### Proof

**CI, every change (no Siril, offline):** generate a small synthetic mosaic in the test, send it through the fake INDI server, and assert that the written data unit equals the input bytes and that the header matches a golden header.

**CI, separate job with real Siril:** the job runs outside `cargo test`, which stays offline and needs neither Siril nor astropy, and pins Siril 1.4.5. If no allowed package source provides it, run the same script by hand before each release.

1. Generate a mosaic of a uniform colored scene (say R 60000, G 30000, B 10000) with even dimensions, for each of the four patterns. A uniform scene makes the result independent of orientation.
2. Run `siril-cli -d <dir> -s <script>` ([headless docs](https://siril.readthedocs.io/en/stable/Headless.html)) with `requires`, then `convert` with `-debayer`.
3. Read the output and assert that interior pixels of each channel hold the intended value. A wrong pattern swaps channels.
4. Negative control: a deliberately wrong `BAYERPAT` must fail.
5. Repeat with odd offsets.
6. Write distinct `GAIN` (including 0), `OFFSET`, `FILTER` and `DATE-OBS` values, `load` and `dumpheader`, and compare.

That `convert -debayer` honors these header keys for FITS input, under headless default preferences, is **not verified**. PR 5 must show it with the negative control.

**Running it.** The CI job `siril` does this on every pull request. It is not a required check, and its result is the evidence for this section. It runs on x86_64 Linux with Siril's 1.4.5 AppImage, whose checksum the job pins. It also opens each written file with astropy 8.0.3, with checksum verification on, and calls `verify('exception')`. By hand, with Siril 1.4.5 installed:

```sh
cargo run -p postvorta-fits --example siril_files -- target/siril-frames
python3 .github/scripts/check-siril.py --siril-cli <path to siril-cli> target/siril-frames
python3 .github/scripts/check-fits.py target/siril-frames   # needs astropy 8.0.3, Python 3.11 or later
```

The first command refuses a directory that exists. Besides the `dumpheader` comparison, the script prints, without checking them, the same keywords from a copy that Siril saved.

**Maintainer, with Siril's test images:**

1. Download [Bayer_test_pattern_v6.tar.gz](https://free-astro.org/download/Bayer_test_pattern_v6.tar.gz), linked from the Siril docs: images covering the combinations of `ROWORDER`, `XBAYROFF`, `YBAYROFF`. Do not commit them: I found no license statement for the files.
2. In Siril 1.4.5, confirm the debayer preferences are at the defaults above.
3. Open each file with debayering on. Record the keywords, the colors seen and whether they match what the archive intends.
4. Repeat steps 3 on a synthetic file written by Postvorta with the same pattern. The `siril_files` example above writes one for each pattern and offset, under `bayer/`.

I did not open the archive, so its contents and expected appearance are not verified. These images prove how Siril interprets the keywords, not what our camera delivers; that is bench check 1.

## 3. Pixel data

FITS 16-bit integers are signed. Unsigned values are stored offset, with `BZERO = 32768` and `BSCALE = 1`, big-endian ([§5.2.2, §5.2.5, Table 11](https://fits.gsfc.nasa.gov/standard40/fits_standard40aa-le.pdf)). INDI creates 16-bit images as `USHORT_IMG` ([`indiccd.cpp`](https://raw.githubusercontent.com/indilib/indi/master/libs/indibase/indiccd.cpp)). Siril reads such data as unsigned 16-bit; it also has fallbacks for signed data that we should never trigger ([`image_format_fits.c`](https://gitlab.com/free-astro/siril/-/raw/master/src/io/image_format_fits.c)).

For raw values to survive unchanged:

- The capture format is 16-bit raw. The ZWO driver also offers 8-bit ([`asi_base.cpp`](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/asi_base.cpp)); `BITPIX` other than 16 stops.
- INDI delivers uncompressed FITS. It can also send XISF, native data or compressed files ([`indiccd.cpp`](https://raw.githubusercontent.com/indilib/indi/master/libs/indibase/indiccd.cpp)); the core selects FITS without compression and stops on anything else.
- `BZERO = 32768`, `BSCALE = 1`, no `BLANK`, dimensions equal to the full frame.
- The core copies the data unit byte for byte, zero-pads to 2880 bytes (§3.3.2), and does no conversion, scaling or flip.
- Camera controls do not alter raw values. The ZWO driver reads gamma, white balance and similar from the camera and does not force them on connect. Whether any of them changes 16-bit raw data is **unknown** (bench check 2). For color cameras it records `WB_R` and `WB_B`.
- The ZWO driver does no bit shifting. Whether the vendor library scales 12-bit data into the high bits (values times 16) rests on **forum posts only** ([example](https://stargazerslounge.com/topic/347561-zwo-asi294mc-pro-bad-calibration-frames/)). Postvorta stores what it receives either way.

## 4. What INDI delivers, and who writes the file

From `addFITSKeywords` in [`indiccd.cpp`](https://raw.githubusercontent.com/indilib/indi/master/libs/indibase/indiccd.cpp) and [`asi_base.cpp`](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/asi_base.cpp):

- **Always:** `ROWORDER`, `INSTRUME`, `EXPTIME`, `PIXSIZE1/2`, `XBINNING`, `YBINNING`, `XPIXSZ`, `YPIXSZ`, `FRAME`, `IMAGETYP`, `DATE-OBS`.
- **Conditional:** `TELESCOP` (the mount's device name), `CCD-TEMP`, `FILTER`, `DARKTIME`, `BAYERPAT`, `XBAYROFF`, `YBAYROFF`, `FOCALLEN`, `APTDIA`, `SCALE`, `PIERSIDE`, `DATAMIN/MAX`, rotator, focuser and sky-quality values.
- **Light frames with coordinates:** `SITELAT`, `SITELONG`, `AIRMASS`, `OBJCTAZ`, `OBJCTALT`, `OBJCTRA`, `OBJCTDEC`, `RA`, `DEC`, `EQUINOX`, optionally WCS.
- **ZWO driver:** `GAIN`, `OFFSET` (three decimals), and `WB_R`, `WB_B` for color.
- **Custom keywords:** any client can add arbitrary keywords through the driver's FITS header property.
- **Not written:** `OBJECT`, `SET-TEMP`.

| Option | Verdict |
| --- | --- |
| Save INDI's file as delivered | No: can contain site data and arbitrary keywords; no `OBJECT`, `SET-TEMP` or frame ID |
| Edit or append to its header | No: a deny-list misses whatever a later driver adds |
| **Build a new file from an allow-list** | **Yes** |

Consequences for the INDI client: request upload to the client only (the driver can also write files itself, which would bypass every rule here; client is the default); never write the received blob or its header to disk, a log or a fixture.

### Rebuilding the header while the image streams in

[ADR 0019](adr/0019-core-builds-fits-files.md) amends [ADR 0005](adr/0005-stream-image-data.md): what is decoded into the temporary file is the rebuilt file, not the delivered one.

1. Decode the delivered header into memory only, up to its `END` card and block boundary. The memory has a fixed limit; a header that exceeds it is refused.
2. Check it and build the allow-list header.
3. Only then create the temporary file. Write the new header, then pass the data bytes through as they arrive. `DATASUM` is known only after the last data byte, so its card is written as a placeholder and filled in before the file is synced.
4. Count every decoded byte of the delivered file. The count must equal the BLOB's `size`, and the delivered header blocks plus the data array rounded up to 2880 bytes. Padding comes from the core, and extra bytes are never written.

A transfer interrupted before step 3 leaves no file. One interrupted later leaves a partial file that holds only the new header.

If a check on the delivered header fails, the frame is not reported as saved. Where the pixels can be read (a single 16-bit unsigned 2-D array), the core writes them under `quarantine/` with an allow-list header that omits every value that failed, and stops with a message naming what disagreed, with the expected and the delivered value where a value differs from the request or the camera, so that the operator can tell a wrong request from a wrong delivery. Where they cannot, nothing is written. A transfer, length or read-back failure leaves the temporary file where it is. [Part G](06-session-journal.md#the-protocol) owns both states.

## 5. Never written without the operator choosing to

**Site location, direct:** `SITELAT`, `SITELONG`, `SITEELEV`, `SITE-LAT`, `SITE-LON`, `OBSLAT`, `OBSLONG` (the names [Siril reads](https://gitlab.com/free-astro/siril/-/raw/master/src/io/fits_keywords.c)); `OBSGEO-X`, `-Y`, `-Z`, `-B`, `-L`, `-H` ([FITS §8.4.1 and §9.2.3](https://fits.gsfc.nasa.gov/standard40/fits_standard40aa-le.pdf)).

**Site location, derived:** `OBJCTALT`, `OBJCTAZ`, `CENTALT`, `CENTAZ`, `AIRMASS`. Altitude and azimuth with a time and a target constrain the observer's position. Also no local time or time zone.

**Serial numbers:** the standard's reserved keyword list (Appendix C) has none for a serial number. The ZWO driver uses the serial only to look up a nickname; I saw it add no serial keyword ([`asi_base.cpp`](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/asi_base.cpp), [`asi_ccd.cpp`](https://raw.githubusercontent.com/indilib/indi-3rdparty/master/indi-asi/asi_ccd.cpp)).

**Personal or free text:** `OBSERVER`, `TELESCOP`, custom keywords, comments from INDI.

**`INSTRUME` caveat:** the ZWO device name is the saved nickname if there is one, otherwise the model name. A nickname is free text, so an operator could put a serial or a person's name in it. The interface should show the value that will be written.

The allow-list enforces all of this. A test feeds an input containing every keyword above (with invented values) and asserts none appears in the output, header or file name. It also cuts the transfer inside the header and inside the data, and asserts that no file under the data root contains any of them. Log messages name rejected keywords, never their values. The one exception is a checked value that differs from the request or the camera (section 4): the alert, and the reason the journal records, give the expected and the delivered value as numbers, or as frame types and Bayer patterns Postvorta knows, never as delivered text.

## 6. File names and folders

```
<data root>/<session-id>/
  <target>/<filter>/lights/<frame-id>.fits
  dark_<exp>s_g<gain>_o<offset>_t<settemp>/darks/<frame-id>.fits
  bias_g<gain>_o<offset>_t<settemp>/biases/<frame-id>.fits
  quarantine/<frame-id>.a<attempt>.fits
  unclaimed/image-<n>.fits
```

- The ID is in the name and in `PVFRAME`, so it can be recovered from disk alone, even after a rename. If they disagree, report it and change nothing.
- `<target>/<filter>/` works as a Siril working directory; add the matching masters or calibration folders.
- Without a filter wheel, the `<filter>` level is `nofilter`. Without a set temperature, the part is `tnone`.
- `<exp>` and `<settemp>` are written as the shortest decimal that reads back the same (`300`, `0.5`, `-10`), with `-0` as `0`.
- Folder components keep `A-Z a-z 0-9 . _ -`; other characters become `-`; no leading dot (each one becomes `-`). Two names that map to the same folder, ignoring case, are refused at configuration time, as is a target that maps to `quarantine`, `unclaimed` or a journal file name (`journal.*`). Headers keep the original text.
- The temporary file sits in the destination folder as `<frame-id>.a<attempt>.part`, so a retry never meets the file an earlier attempt left. The final name has no attempt number.
- [Part G](06-session-journal.md#the-frame-commit) owns the commit, folder creation and recovery; no step may replace an existing file. [ADR 0021](adr/0021-frame-file-names.md) amends [ADR 0006](adr/0006-frame-commit-protocol.md) for these folders.
- Names carry no site, serial or person.
- **Requirement on part G:** the frame ID is unique across sessions, limited to `A-Z a-z 0-9 -`, at most 64 characters, and preferably sorts in capture order.

## 7. FITS library

| Option | License | Notes |
| --- | --- | --- |
| **Own writer and reader** | ours | One header unit, one 2-D 16-bit array: 80-character cards, 2880-byte blocks, byte-for-byte data. **Chosen** |
| [fitsio](https://crates.io/crates/fitsio) + [CFITSIO](https://github.com/HEASARC/cfitsio) | crate MIT/Apache-2.0; CFITSIO has its own [permissive NASA notice](https://raw.githubusercontent.com/HEASARC/cfitsio/develop/licenses/License.txt) | Mature C library, but adds a C dependency and a license outside the pre-approved list (needs owner sign-off) |
| [fitsrs](https://github.com/cds-astro/fitsrs) | Apache-2.0 OR MIT, includes code ported from CFITSIO | [README](https://raw.githubusercontent.com/cds-astro/fitsrs/master/README.md): no writer, none planned |
| Newer pure-Rust writers ([fitsio-pure](https://github.com/OrbitalCommons/fitsio-pure), [fitskit](https://github.com/ssmichael1/fitskit), fits-io, fitsy) | not checked | Found by search only; maturity, license and releases not examined |

Independent checks of our writer are the golden bytes (reviewed against the standard) and the Siril job. If part A reaches a different crate verdict, reconcile before either is accepted.

## 8. Verifying WBPP later

The alpha claims Siril only. To claim WBPP, someone with a PixInsight license would:

1. Record the PixInsight and WBPP versions, and read the keyword handling in the installed script, which should replace the forum evidence above.
2. Load a small real set (lights in two filters, a color set, darks, bias, and flats made elsewhere).
3. Record the detected type, filter, binning and exposure for every file.
4. Add `GAIN`, `OFFSET` and `SET-TEMP` as grouping keywords and record the groups.
5. Run the pipeline and record which masters each light received.
6. Debayer color frames with default FITS preferences and compare colors with Siril's, including odd offsets.
7. Confirm that omitted optional keywords and the `PV*` keywords cause no error.

## Bench checks

None of these has been run. A simulator cannot settle them. The checks are filed as issues with the label `bench`: check 1 is [#78](https://github.com/ceebeelabs/postvorta/issues/78), 2 is [#79](https://github.com/ceebeelabs/postvorta/issues/79), 3 is [#80](https://github.com/ceebeelabs/postvorta/issues/80), 4 is [#81](https://github.com/ceebeelabs/postvorta/issues/81), and 5 is [#82](https://github.com/ceebeelabs/postvorta/issues/82).

1. **Row order and Bayer pattern.** Equipment: the ZWO color camera with a lens or telescope. Image a daylight target with an asymmetric shape and distinct red and blue patches, 16-bit raw, flip off. Record camera model, driver version, `ROWORDER`, `BAYERPAT`, offsets, whether Siril's debayered colors are right, and which way up it appears. Repeat once with vertical flip on and record what happens.
2. **Raw values.** Equipment: ASI1600MM Pro and the color camera, capped. Take bias frames; record minimum, maximum, whether all values are multiples of 16, and the median as offset changes. With a fixed, stable light source (and capped), change gamma, then white balance red and blue (color), and record whether pixel statistics change beyond noise.
3. **What INDI really sends.** Equipment: both imaging cameras, filter wheel, mount. Capture a light and a dark of each. Record the keyword list and value formats, the offsets written, `GAIN` at 0, `INSTRUME` with and without a nickname and with two ZWO cameras connected, any serial anywhere in the header, and `CCD-TEMP` against the driver's panel. Record only the **names** of site keywords, never values.
4. **Start time.** Equipment: a camera and the Mac with synchronized time. Image a screen showing UTC to the millisecond and record the difference from `DATE-OBS`.
5. **Siril on a real dataset (milestone M5).** Equipment: the reference rig. Process lights, darks and bias written by Postvorta in Siril 1.4.5 with the stock script and one path-parsing pattern. Record any warning, the values `dumpheader` shows and whether calibration used the intended masters.

## Verified by the `siril` job

From the job's log with Siril 1.4.5 (x86_64 AppImage) and astropy 8.0.3:

- `GAIN = 0`: `dumpheader` shows `0`, and Siril's saved copy holds `GAIN` `'0'`, so it is not treated as unset. The job asserts both. (`OFFSET` 8, `FILTER` `Ha` and `DATE-OBS` also read back unchanged; `OFFSET` 0 was not tried.)
- `DATE-OBS` with milliseconds: `2000-01-02T03:04:05.678` is shown unchanged by `dumpheader`. The saved copy holds `2000-01-02T03:04:05.678000` (six decimals).
- `siril-cli` with `convert -debayer` on the generated mosaics: all sixteen `bayer/*` cases (four patterns, offsets 0 and 1 in x and y) give the intended R, G, B (60000, 30000, 10000). The log lines given for this change do not show the negative control (a wrong `BAYERPAT`) or a comparison with the interactive path, so those stay unverified. A pinned Siril is installed in CI from its AppImage with a checksum.

## Not verified

- Any official WBPP list of keywords, accepted `IMAGETYP` values, temperature matching or `XBAYROFF` handling.
- Accepted `IMAGETYP` values in Siril features other than the stock script (only the keyword parser and that one mono script were read; the color script was not).
- Whether Siril keeps `OFFSET = 0` or treats it as unset (the job writes `OFFSET` 8, not 0).
- That `convert -debayer` applies the keywords as the interactive path does, and the negative control's result (not shown in the log lines read for this change).
- Contents, license and expected output of Siril's own Bayer test images (the maintainer check below).
- The default values INDI writes for `XBAYROFF` and `YBAYROFF` with the ZWO driver.
- The INDI property names and message sequence for choosing format, compression, upload mode and flip (belongs to part B).
- Whether the ZWO driver adds an index to the names of identical cameras.
- The ZWO SDK's own documentation on bit scaling and white balance.
- Whether other tools ignore `.fits.part` files, and macOS filesystem case behavior (the case-insensitive collision rule is a precaution).
- CFITSIO's current version.

## Decisions

- [ADR 0017: FITS header set](adr/0017-fits-header-set.md)
- [ADR 0018: FITS row order and Bayer handling](adr/0018-fits-row-order-and-bayer.md)
- [ADR 0019: The core builds each FITS file](adr/0019-core-builds-fits-files.md)
- [ADR 0020: Our own minimal FITS writer and reader](adr/0020-own-fits-writer.md)
- [ADR 0021: Frame file names and folders](adr/0021-frame-file-names.md)
