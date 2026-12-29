"""Read literal text resources from build-tools 36 binary APK dumps."""
import re

from homesafe import Blocked


_TYPE = re.compile(r"  type ([a-z][a-z0-9_]*) id=([0-9a-f]{2}) entryCount=([1-9][0-9]{0,4})")
_ENTRY = re.compile(r"    resource 0x7f([0-9a-f]{2})([0-9a-f]{4}) ([a-z][a-z0-9_]*)/([A-Za-z0-9_.$-]+)")
_CONFIG = re.compile(r"      \(((?:[A-Za-z0-9+_]+(?:-[A-Za-z0-9+_]+)*)?)\) (.+)")
_LITERAL = r'"(?:[^"\\]|\\.)*"'
_ITEM = re.compile(r"        (zero|one|two|few|many|other)=" + _LITERAL)


def _require(condition):
    if not condition:
        raise Blocked("invalid split text resource table")


def _text(kind, rows):
    configs = {}
    index = 0
    while index < len(rows):
        match = _CONFIG.fullmatch(rows[index])
        _require(match)
        qualifier, value = match.groups()
        _require(qualifier not in configs)
        start = index
        index += 1
        if kind == "string":
            _require(re.fullmatch(_LITERAL, value))
        else:
            size = re.fullmatch(r"\(plurals\) size=([1-6])", value)
            _require(size)
            quantities = set()
            for _ in range(int(size[1])):
                _require(index < len(rows))
                item = _ITEM.fullmatch(rows[index])
                _require(item and item[1] not in quantities)
                quantities.add(item[1])
                index += 1
            _require("other" in quantities)
        configs[qualifier] = rows[start:index]
    return tuple(row for qualifier in sorted(configs) for row in configs[qualifier])


def parse_text(output: bytes, package: str) -> dict[str, tuple]:
    """Validate table structure before dropping IDs and grouping by resource name."""
    try:
        lines = output.decode("utf-8").removesuffix("\n").split("\n")
    except UnicodeDecodeError:
        raise Blocked("invalid split text resource table") from None
    _require(b"\0" not in output and b"\r" not in output and len(lines) > 2)
    _require(lines[:2] == ["Binary APK", f"Package name={package} id=7f"])
    types, type_ids = set(), set()
    result = {}
    index = 2
    while index < len(lines):
        header = _TYPE.fullmatch(lines[index])
        _require(header)
        kind, type_id, count = header.groups()
        _require(kind not in types and type_id not in type_ids and type_id != "00")
        types.add(kind)
        type_ids.add(type_id)
        index += 1
        names, ids = set(), set()
        for _ in range(int(count)):
            _require(index < len(lines))
            entry = _ENTRY.fullmatch(lines[index])
            _require(entry and entry[1] == type_id and entry[3] == kind)
            _require(entry[2] not in ids and entry[4] not in names)
            ids.add(entry[2])
            names.add(entry[4])
            index += 1
            start = index
            while index < len(lines) and lines[index].startswith("      "):
                index += 1
            _require(index > start)
            if kind in ("string", "plurals"):
                result[f"{kind}/{entry[4]}"] = _text(kind, lines[start:index])
    return result
