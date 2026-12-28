#!/usr/bin/env python3
"""Rebuilds display.woff2: Noto Sans CJK SC Black with only the characters that the pages show
in headings, keycaps and numbered lists. Needs fonttools and brotli.

usage: python3 site/subset-font.py [NotoSansCJK-Black.ttc]
"""
import sys
from html.parser import HTMLParser
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTCollection

HERE = Path(__file__).parent
SOURCE = "/usr/share/fonts/opentype/noto/NotoSansCJK-Black.ttc"
DISPLAY_TAGS = {"h1", "h2", "h3", "kbd"}


class DisplayText(HTMLParser):
    depth = 0
    chars = set("0123456789v.")  # version and list numbers are not in the markup

    def handle_starttag(self, tag, attrs):
        self.depth += tag in DISPLAY_TAGS

    def handle_endtag(self, tag):
        self.depth -= tag in DISPLAY_TAGS

    def handle_data(self, data):
        if self.depth:
            self.chars |= set(data) - set("\n")


text = DisplayText()
for page in ("index.html", "en/index.html"):
    text.feed((HERE / page).read_text(encoding="utf-8"))

fonts = TTCollection(sys.argv[1] if len(sys.argv) > 1 else SOURCE).fonts
font = next(f for f in fonts if f["name"].getDebugName(1).startswith("Noto Sans CJK SC"))
options = subset.Options(flavor="woff2", layout_features=["kern", "palt"])
options.name_IDs += [13, 14]  # the font license, which has to travel with the font
subsetter = subset.Subsetter(options)
subsetter.populate(text="".join(text.chars))
subsetter.subset(font)
subset.save_font(font, str(HERE / "display.woff2"), options)
print(f"{len(text.chars)} characters, {(HERE / 'display.woff2').stat().st_size} bytes")
