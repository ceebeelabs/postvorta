# Fixtures

`journal.jsonl`: a journal of format version 1, with invented values. It was
written by hand from the format in `docs/06-session-journal.md` with Python's
`json` and `zlib.crc32`, not by the code under test. Its last record is a
dither intent.
