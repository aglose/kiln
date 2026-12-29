"""Synthetic Android build-tools 36 aapt2 text tables. No APK or SDK needed."""
import unittest

from homesafe import Blocked
from homesafe_split_text import parse_text


PACKAGE = "private.example"
HEADER = b"Binary APK\nPackage name=private.example id=7f\n"
STRINGS = b"""  type string id=10 entryCount=2
    resource 0x7f100001 string/title
      () "Private title"
      (es) "T\xc3\xadtulo"
    resource 0x7f100002 string/subtitle
      (es-rMX) "Private subtitle"
"""
PLURALS = b"""  type plurals id=0f entryCount=1
    resource 0x7f0f0001 plurals/messages
      (es) (plurals) size=2
        one="Private message"
        other="%d messages"
"""


class SplitText(unittest.TestCase):
    def test_preserves_values_locales_and_quantities_ignoring_ids_and_order(self):
        actual = parse_text(HEADER + STRINGS + PLURALS, PACKAGE)
        self.assertEqual(actual, {
            "string/title": ('      () "Private title"', '      (es) "Título"'),
            "string/subtitle": ('      (es-rMX) "Private subtitle"',),
            "plurals/messages": ('      (es) (plurals) size=2', '        one="Private message"',
                                 '        other="%d messages"'),
        })
        # Renumber both type and entry IDs, reverse records and reorder locales.
        kind, first, second = STRINGS.split(b"    resource ")
        ident, default, translated = first.splitlines(keepends=True)
        reordered = kind + b"    resource " + second + b"    resource " + ident + translated + default
        reordered = reordered.replace(b"id=10", b"id=12").replace(b"7f10000", b"7f12001")
        self.assertEqual(parse_text(HEADER + PLURALS + reordered, PACKAGE), actual)

    def test_non_text_tables_and_escaped_string_literals(self):
        drawable = b"""  type drawable id=05 entryCount=1
    resource 0x7f050001 drawable/private
      () (file) res/drawable/private.xml type=XML
"""
        self.assertEqual(parse_text(HEADER + drawable, PACKAGE), {})
        literal = rb'Private \"title\"\nnext line'
        text = STRINGS.replace(b"Private title", literal)
        values = parse_text(HEADER + drawable + text, PACKAGE)
        self.assertEqual(values["string/title"][0], '      () "' + literal.decode() + '"')

    def test_malformed_or_ambiguous_tables_never_reveal_payload(self):
        table = HEADER + STRINGS + PLURALS
        for index, bad in enumerate((
            b"", HEADER, table.replace(b"Binary APK", b"Proto APK"), HEADER + table,
            table + STRINGS, table.replace(b"0f", b"10"), table.replace(b"other=", b"many="),
            table.replace(b"private.example", b"private.other"), table.replace(b"title", b"\xff"),
            table.replace(b"7f100002", b"7f100001"), table.replace(b"7f100001", b"7f120001"),
            table.replace(b"string/subtitle", b"string/title"), table.replace(b"(es-rMX) \"Private subtitle\"\n", b""),
            table.replace(b"entryCount=2", b"entryCount=3"), table.replace(b'(es) "T', b'() "T'),
            table.replace(b'"Private title"', b"@string/subtitle"), table.replace(b"size=2", b"size=3"),
            table.replace(b"one=", b"other="), table.replace(b"one=", b"unexpected="),
            table.replace(b'"Private message"', b"@string/title"), table + b"        malformed private text\n",
        )):
            with self.subTest(index=index), self.assertRaises(Blocked) as error:
                parse_text(bad, PACKAGE)
            self.assertEqual(str(error.exception), "invalid split text resource table")
