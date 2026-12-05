#!/usr/bin/env python3
"""Check the writer's files with astropy, a reader independent of Postvorta.

Usage: check-fits.py <directory>

Every *.fits file under the directory is opened with checksum verification on
and must pass verify('exception'). Needs astropy; CI pins the version in
.github/workflows/ci.yml.
"""

import pathlib
import sys
import tempfile
import warnings

import astropy
from astropy.io import fits

# The writer's header fits one block, so the data starts here.
DATA_AT = 2880


def verify(path):
    # A wrong checksum is only a warning in astropy, so warnings are errors.
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        with fits.open(path, checksum=True) as hdus:
            hdus.verify("exception")
            if len(hdus) != 1:
                raise ValueError(f"{len(hdus)} HDUs, not 1")
            # Without the card, astropy has no checksum to verify.
            if "DATASUM" not in hdus[0].header:
                raise ValueError("no DATASUM")
            hdus[0].data


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: check-fits.py <directory>")
    root = pathlib.Path(sys.argv[1])
    paths = sorted(root.rglob("*.fits"))
    if not paths:
        sys.exit("no *.fits files to check")
    print(f"astropy {astropy.__version__}")

    failed = 0
    for path in paths:
        try:
            verify(path)
            print(f"ok    {path.relative_to(root)}")
        except Exception as error:
            failed += 1
            print(f"FAIL  {path.relative_to(root)}: {error!r}")

    # The control: a changed data byte must be noticed.
    with tempfile.TemporaryDirectory() as directory:
        changed = pathlib.Path(directory) / "changed.fits"
        data = bytearray(paths[0].read_bytes())
        data[DATA_AT] ^= 1
        changed.write_bytes(data)
        try:
            verify(changed)
            failed += 1
            print("FAIL  control: a changed data byte passed")
        except Exception as error:
            print(f"ok    control: a changed data byte is refused: {error}")

    print(f"{len(paths)} files, {failed} failures")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
