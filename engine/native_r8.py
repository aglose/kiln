"""Extra GraalVM registrations for R8's reflective metadata writer."""
import struct
from zipfile import ZipFile


def header(code):
    """Of a class file: its name, its superclass and interfaces, and whether a field has an annotation that is kept for run time."""
    count, at, pool, i = struct.unpack_from(">H", code, 8)[0], 10, {}, 1
    while i < count:
        tag = code[at]
        if tag == 1:
            size = struct.unpack_from(">H", code, at + 1)[0]
            pool[i] = code[at + 3:at + 3 + size]
            at += size
        elif tag == 7:
            pool[i] = struct.unpack_from(">H", code, at + 1)[0]
        at += {1: 3, 7: 3, 8: 3, 16: 3, 19: 3, 20: 3, 15: 4, 5: 9, 6: 9}.get(tag, 5)
        i += 2 if tag in (5, 6) else 1
    name, above, interfaces = struct.unpack_from(">HHH", code, at + 2)
    parents = [p for p in (above, *struct.unpack_from(f">{interfaces}H", code, at + 8)) if p]
    at += 8 + 2 * interfaces
    fields, at, marked = struct.unpack_from(">H", code, at)[0], at + 2, False
    for _ in range(fields):
        attributes, at = struct.unpack_from(">H", code, at + 6)[0], at + 8
        for _ in range(attributes):
            attribute, size = struct.unpack_from(">HI", code, at)
            marked |= pool[attribute] == b"RuntimeVisibleAnnotations"
            at += 6 + size
    text = lambda index: pool[pool[index]].decode()
    return text(name), [text(p) for p in parents], marked


def records(paths):
    """R8 writes r8.json from classes and names of fields that it looks up as it runs. An app that trains the program reaches only some
    of these classes, so all come from the jars: those with marked fields, those behind R8's interfaces for this file, and what extends them."""
    parents, found = {}, set()
    for path in paths:
        with ZipFile(path) as jar:
            for n in jar.namelist():
                if n.endswith(".class") and not n.startswith("META-INF/") and not n.endswith("module-info.class"):
                    name, above, marked = header(jar.read(n))
                    parents[name] = above
                    if marked or name.startswith("com/android/tools/r8/metadata/"):
                        found.add(name)
    while more := {n for n, above in parents.items() if n not in found and not found.isdisjoint(above)}:
        found |= more
    return {"reflection": [{"type": n.replace("/", "."), "allDeclaredFields": True, "allDeclaredConstructors": True, "allDeclaredMethods": True} for n in sorted(found)]}
