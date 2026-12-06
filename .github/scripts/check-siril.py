#!/usr/bin/env python3
"""Check how Siril reads the writer's headers and Bayer keywords.

Usage: check-siril.py --siril-cli <path> <directory>

The directory is the one written by the postvorta-fits example siril_files
(docs/05-fits.md, "Proof"). It is only read: Siril works on copies in a
temporary directory, with an empty home directory so that its preferences are
the defaults. Standard library only.
"""

import argparse
import array
import os
import pathlib
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

SIRIL_VERSION = "1.4.5"

# Red, green and blue of the scene that siril_files draws.
SCENE = (60000, 30000, 10000)
# What an RGGB mosaic labeled BGGR must give: red and blue change places.
SWAPPED = (SCENE[2], SCENE[1], SCENE[0])
# Far below the smallest difference between two channels.
TOLERANCE = 100
# Pixels left out at each edge, where debayering has fewer neighbors.
MARGIN = 16

PATTERNS = ("rggb", "bggr", "grbg", "gbrg")
BAYER_CASES = [f"{p}_x{x}_y{y}" for p in PATTERNS for x in (0, 1) for y in (0, 1)]

HEADER_CASES = {
    "gain-zero": {
        "GAIN": 0,
        "OFFSET": 8,
        "FILTER": "Ha",
        "DATE-OBS": "2000-01-02T03:04:05.678",
    },
    "gain-139": {
        "GAIN": 139,
        "OFFSET": 21,
        "FILTER": "OIII",
        "DATE-OBS": "2001-11-12T13:14:15.016",
    },
}

# What Siril's saved copy must hold, where the job's log has shown it: Siril
# 1.4.5 keeps GAIN 0 and does not treat it as unset.
SAVED_CASES = {"gain-zero": {"GAIN": "0"}}


class Failure(Exception):
    pass


def reap_group(pid):
    """Waits for every process Siril started, then ends any that stay.

    Siril may leave a child writing a Python venv under the home directory
    after it exits; removing the directory meanwhile fails.
    """
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            os.killpg(pid, 0)
        except ProcessLookupError:
            return
        time.sleep(0.2)
    print(f"note: processes of siril-cli ({pid}) still running after 30 s, ending them")
    try:
        os.killpg(pid, signal.SIGKILL)
    except ProcessLookupError:
        return
    time.sleep(0.5)


def run_siril(siril, directory, commands, environment):
    """Runs a script in `directory` and returns everything Siril printed."""
    script = directory / "check.ssf"
    script.write_text("".join(f"{line}\n" for line in [f"requires {SIRIL_VERSION}", *commands]))
    # Its own process group, so that its children can be waited for.
    process = subprocess.Popen(
        [siril, "-d", str(directory), "-s", str(script)],
        env=environment,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    try:
        stdout, _ = process.communicate(timeout=120)
    except subprocess.TimeoutExpired as error:
        os.killpg(process.pid, signal.SIGKILL)
        stdout, _ = process.communicate()
        output = stdout.decode(errors="replace")
        raise Failure(f"siril-cli did not finish in 120 s:\n{output}") from error
    finally:
        reap_group(process.pid)
    output = stdout.decode(errors="replace")
    if process.returncode != 0:
        raise Failure(f"siril-cli exited with {process.returncode}:\n{output}")
    return output


def read_cards(data):
    """The keywords of a FITS header, and where the data starts."""
    cards = {}
    for at in range(0, len(data), 80):
        card = data[at : at + 80].decode("ascii", errors="replace")
        keyword = card[:8].rstrip()
        if keyword == "END":
            return cards, (at // 2880 + 1) * 2880
        if card[8:10] == "= ":
            text = card[10:].strip()
            if text.startswith("'"):
                cards[keyword] = text[1:].split("'")[0].rstrip()
            else:
                cards[keyword] = text.split("/")[0].strip()
    raise Failure("a FITS header without END")


def read_planes(path):
    """The three color planes of an image Siril wrote, on the 16-bit scale."""
    data = path.read_bytes()
    cards, start = read_cards(data)
    shape = [int(cards.get(f"NAXIS{axis}", 0)) for axis in (1, 2, 3)]
    width, height, planes = shape
    bitpix = int(cards["BITPIX"])
    if cards.get("NAXIS") != "3" or planes != 3:
        raise Failure(f"{path.name} is not a three-channel image: {cards}")
    codes = {16: "h", -32: "f"}
    if bitpix not in codes:
        raise Failure(f"{path.name} has BITPIX {bitpix}")
    values = array.array(codes[bitpix])
    count = width * height * planes
    values.frombytes(data[start : start + count * values.itemsize])
    if len(values) != count:
        raise Failure(f"{path.name} is cut short")
    if sys.byteorder == "little":
        values.byteswap()
    zero = float(cards.get("BZERO", 0))
    # Siril's 32-bit float images run from 0 to 1.
    scale = float(cards.get("BSCALE", 1))
    full = 65535 if bitpix == -32 else 1
    size = width * height
    return width, height, [
        [(zero + scale * v) * full for v in values[i * size : (i + 1) * size]] for i in range(3)
    ]


def interior_ranges(path):
    """The lowest and highest interior value of each channel."""
    width, height, planes = read_planes(path)
    ranges = []
    for plane in planes:
        inner = [
            plane[row * width + column]
            for row in range(MARGIN, height - MARGIN)
            for column in range(MARGIN, width - MARGIN)
        ]
        if not inner:
            raise Failure(f"{path.name} is too small: {width} x {height}")
        ranges.append((min(inner), max(inner)))
    return ranges


def holds(ranges, expected):
    return all(
        abs(low - want) <= TOLERANCE and abs(high - want) <= TOLERANCE
        for (low, high), want in zip(ranges, expected)
    )


def shown(ranges):
    return "  ".join(f"{name} {low:.0f}..{high:.0f}" for name, (low, high) in zip("RGB", ranges))


def debayer(siril, work, environment):
    output = run_siril(siril, work, ["convert out -debayer"], environment)
    images = sorted(work.glob("out*.fit"))
    if len(images) != 1:
        names = sorted(path.name for path in work.iterdir())
        raise Failure(f"expected one converted image, found {names}:\n{output}")
    return interior_ranges(images[0])


def dumped_value(output, keyword):
    """The value of `keyword` in the header that dumpheader printed."""
    pattern = rf"(?<![A-Z0-9_-]){re.escape(keyword)} *= *('(?:[^']|'')*'|[^\s/']+)"
    found = set(re.findall(pattern, output))
    if len(found) != 1:
        raise Failure(f"{keyword} appears with {len(found)} values: {sorted(found)}")
    value = found.pop()
    return value[1:-1].rstrip() if value.startswith("'") else value


def check_header(siril, work, expected, environment, saved_expected=None):
    output = run_siril(
        siril, work, ["load frame.fits", "dumpheader", "save saved"], environment
    )
    print(output)
    wrong = []
    for keyword, want in expected.items():
        got = dumped_value(output, keyword)
        same = got == want if isinstance(want, str) else float(got) == want
        print(f"      {keyword}: wrote {want!r}, dumpheader shows {got!r}")
        if not same:
            wrong.append(keyword)
    # What Siril writes again from the values it parsed: printed for the
    # record, and checked where saved_expected names a keyword.
    copies = sorted(work.glob("saved.fit*"))
    if saved_expected and len(copies) != 1:
        raise Failure(f"expected one saved copy, found {[c.name for c in copies]}")
    for saved in copies:
        cards, _ = read_cards(saved.read_bytes())
        kept = {keyword: cards.get(keyword) for keyword in expected}
        print(f"      note, Siril's saved copy holds: {kept}")
        for keyword, want in (saved_expected or {}).items():
            if cards.get(keyword) != want:
                wrong.append(f"{keyword} in the saved copy ({cards.get(keyword)!r}, wrote {want!r})")
    if wrong:
        raise Failure(f"dumpheader differs in {', '.join(wrong)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--siril-cli", required=True)
    parser.add_argument("directory", type=pathlib.Path)
    arguments = parser.parse_args()
    # Siril runs with its working directory elsewhere.
    siril = shutil.which(arguments.siril_cli)
    if siril is None:
        sys.exit(f"not a program: {arguments.siril_cli}")
    siril = os.path.abspath(siril)

    failed = []
    # Not TemporaryDirectory: a failure to remove it must not fail the checks.
    temporary = tempfile.mkdtemp()
    try:
        temporary = pathlib.Path(temporary)
        home = temporary / "home"
        home.mkdir()
        environment = dict(
            os.environ,
            HOME=str(home),
            XDG_CONFIG_HOME=str(home / ".config"),
            XDG_DATA_HOME=str(home / ".local/share"),
            XDG_CACHE_HOME=str(home / ".cache"),
            LC_ALL="C.UTF-8",
        )

        version = subprocess.run(
            [siril, "--version"],
            env=environment,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=120,
            check=False,
        )
        text = version.stdout.decode(errors="replace").strip()
        print(f"siril-cli --version (exit {version.returncode}): {text}")
        if version.returncode != 0 or not re.search(
            rf"(?<![\d.]){re.escape(SIRIL_VERSION)}(?![\d.])", text
        ):
            sys.exit(f"this check needs Siril {SIRIL_VERSION}")

        def copy(case):
            work = temporary / "work" / case
            work.mkdir(parents=True)
            shutil.copyfile(arguments.directory / case / "frame.fits", work / "frame.fits")
            return work

        def check(name, body):
            try:
                body()
                print(f"ok    {name}")
            except (Failure, OSError, KeyError, ValueError) as error:
                failed.append(name)
                print(f"FAIL  {name}: {error}")
            sys.stdout.flush()

        def right_colors(case):
            ranges = debayer(siril, copy(case), environment)
            print(f"      {shown(ranges)}")
            if not holds(ranges, SCENE):
                raise Failure(f"expected R, G, B = {SCENE}")

        def wrong_bayerpat():
            ranges = debayer(siril, copy("wrong-bayerpat"), environment)
            print(f"      {shown(ranges)}")
            if holds(ranges, SCENE):
                raise Failure("a wrong BAYERPAT passed the color check")
            # Failing for this reason shows that Siril read the keyword.
            if not holds(ranges, SWAPPED):
                raise Failure(f"expected red and blue swapped, {SWAPPED}")

        for case in BAYER_CASES:
            check(f"bayer/{case}", lambda case=case: right_colors(f"bayer/{case}"))
        check("wrong BAYERPAT is caught", wrong_bayerpat)
        for case, expected in HEADER_CASES.items():
            check(
                f"header/{case}",
                lambda case=case, expected=expected: check_header(
                    siril,
                    copy(f"header/{case}"),
                    expected,
                    environment,
                    SAVED_CASES.get(case),
                ),
            )

    finally:
        shutil.rmtree(temporary, ignore_errors=True)
        if os.path.exists(temporary):
            print(f"note: could not remove {temporary}; the checks above stand")

    total = len(BAYER_CASES) + 1 + len(HEADER_CASES)
    print(f"{total} checks, {len(failed)} failed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
