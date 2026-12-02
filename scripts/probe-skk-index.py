"""Probe a compact, range-readable index against a local SKK dictionary.

The report contains counts and sizes only. An index file is optional.
"""

import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
from struct import Struct


OFFSET = Struct("<I")
HEADER = Struct("<8sI")
MAGIC = b"DIYSORT2"
RECORD_ENCODING = "utf-16-le"
SEPARATOR = b"\0\0"
MAX_SOURCE_BYTES = 8 * 1024 * 1024
MAX_INDEX_BYTES = 5 * 1024 * 1024
MAX_RECORD_BYTES = 65_536
MAX_CODE_POINTS = 4096
MAX_CANDIDATES = 1024
CONCAT = re.compile(r'\(concat "((?:[^"\\]|\\[0-3][0-7]{2})*)"\)')
OCTAL = re.compile(r"\\([0-3][0-7]{2})")


def literal_surface(token):
    surface = token.partition(";")[0]
    if surface.startswith("(concat "):
        match = CONCAT.fullmatch(surface)
        if not match:
            raise ValueError("unsupported concat candidate")
        surface = OCTAL.sub(lambda escape: chr(int(escape[1], 8)), match[1])
    if not surface or len(surface) > MAX_CODE_POINTS or "\0" in surface:
        raise ValueError("invalid candidate")
    return surface


def read_dictionary(raw, encoding):
    entries = {}
    sections = Counter()
    section = "header"
    for number, line in enumerate(raw.decode(encoding).splitlines(), 1):
        if line in (";; okuri-ari entries.", ";; okuri-nasi entries."):
            section = line.split()[1]
        if not line or line.startswith(";"):
            continue
        key, separator, field = line.partition(" ")
        if (not key or len(key) > MAX_CODE_POINTS or "\0" in key
                or not separator or not field.startswith("/") or not field.endswith("/")):
            raise ValueError(f"invalid entry on line {number}")
        tokens = field[1:-1].split("/", MAX_CANDIDATES)
        prior = entries.setdefault(key.encode("utf-8"), [])
        if len(prior) + len(tokens) > MAX_CANDIDATES:
            raise ValueError(f"too many candidates on line {number}")
        try:
            candidates = tuple(literal_surface(token) for token in tokens)
        except ValueError as error:
            raise ValueError(f"invalid candidate on line {number}: {error}") from error
        prior.extend(candidates)
        sections[section] += 1
    return entries, sections


def build_index(entries):
    offsets = bytearray()
    records = bytearray()
    ordered = sorted((key.decode("utf-8").encode(RECORD_ENCODING), candidates)
                     for key, candidates in entries.items())
    prefix_bytes = HEADER.size + (len(entries) + 1) * OFFSET.size
    if prefix_bytes > MAX_INDEX_BYTES:
        raise ValueError("offset table exceeds the index size limit")
    for key, candidates in ordered:
        record = SEPARATOR.join((key, *(item.encode(RECORD_ENCODING) for item in candidates)))
        if len(record) > MAX_RECORD_BYTES or prefix_bytes + len(records) + len(record) > MAX_INDEX_BYTES:
            raise ValueError("record or index exceeds the size limit")
        offsets.extend(OFFSET.pack(len(records)))
        records.extend(record)
    offsets.extend(OFFSET.pack(len(records)))
    return HEADER.pack(MAGIC, len(entries)) + offsets + records


def lookup(index, key):
    key = key.decode("utf-8").encode(RECORD_ENCODING)
    magic, count = HEADER.unpack_from(index)
    if magic != MAGIC:
        raise ValueError("invalid probe index")
    records_start = HEADER.size + (count + 1) * OFFSET.size
    lo, hi = 0, count
    probes = 0
    while lo < hi:
        mid = (lo + hi) // 2
        offset = HEADER.size + mid * OFFSET.size
        start = records_start + OFFSET.unpack_from(index, offset)[0]
        end = records_start + OFFSET.unpack_from(index, offset + OFFSET.size)[0]
        record = index[start:end]
        split = record.find(SEPARATOR)
        while split >= 0 and split % 2:
            split = record.find(SEPARATOR, split + 1)
        if split < 0:
            raise ValueError("missing record separator")
        record_key = record[:split]
        probes += 1
        if key == record_key:
            return record[split + 2:].decode(RECORD_ENCODING).split("\0"), probes
        if key < record_key:
            hi = mid
        else:
            lo = mid + 1
    return [], probes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dictionary", type=Path)
    parser.add_argument("--encoding", default="euc_jp")
    parser.add_argument("--index-output", type=Path, help="write a new local index file")
    args = parser.parse_args()
    with args.dictionary.open("rb") as source:
        raw = source.read(MAX_SOURCE_BYTES + 1)
    if len(raw) > MAX_SOURCE_BYTES:
        raise ValueError("SKK source exceeds the importer size limit")
    entries, sections = read_dictionary(raw, args.encoding)
    index = build_index(entries)
    max_probes = 0
    for key, expected in entries.items():
        actual, probes = lookup(index, key)
        if actual != expected:
            raise ValueError("candidate order or content changed during indexing")
        max_probes = max(probes, max_probes)
    if any(lookup(index, key)[0] for key in (b"", b"\0", "\U0010ffff".encode("utf-8"))):
        raise ValueError("an absent key returned candidates")
    if args.index_output is not None:
        with args.index_output.open("xb") as output:
            output.write(index)
    max_record_bytes = max(
        (len(key.decode("utf-8").encode(RECORD_ENCODING))
         + sum(2 + len(item.encode(RECORD_ENCODING)) for item in candidates)
         for key, candidates in entries.items()),
        default=0,
    )
    print(json.dumps({
        "sha256": sha256(raw).hexdigest(),
        "sourceBytes": len(raw),
        "sourceRowsBySection": sections,
        "distinctKeysChecked": len(entries),
        "candidatesChecked": sum(map(len, entries.values())),
        "maxCandidatesPerKey": max(map(len, entries.values()), default=0),
        "keysOver64Candidates": sum(len(items) > 64 for items in entries.values()),
        "indexBytes": len(index),
        "maxRecordBytes": max_record_bytes,
        "maxBinarySearchProbes": max_probes,
    }, indent=2))


if __name__ == "__main__":
    main()
