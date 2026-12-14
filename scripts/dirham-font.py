#!/usr/bin/env python3
"""Builds the one-glyph font of the UAE Dirham sign (U+20C3, Unicode 18.0) that the PDFs and the web app fall back to
for that character only, as operating-system fonts lag behind (B158). The glyph follows the Central Bank of the UAE's
symbol: a capital D crossed by two horizontal bars that reach past its stem. Our own drawing, AGPL like the rest.
Usage: python3 -I scripts/dirham-font.py   (writes backend/assets/fonts/FiscenvoDirham.ttf and web/static/fonts/dirham.woff2)
Requires fontTools (and brotli for the WOFF2)."""
import os
import sys

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UPEM, ASC, DESC = 1000, 800, -200


def rect(pen, x0, y0, x1, y1):
    pen.moveTo((x0, y0)); pen.lineTo((x0, y1)); pen.lineTo((x1, y1)); pen.lineTo((x1, y0)); pen.closePath()


def dirham():
    pen = TTGlyphPen(None)
    # The D: a stem and a bowl, as an outer contour with a counter (opposite winding).
    stem_l, stem_r, top, bottom = 170, 270, 700, 0
    pen.moveTo((stem_l, bottom)); pen.lineTo((stem_l, top)); pen.lineTo((430, top))
    pen.qCurveTo((680, top), (680, 350)); pen.qCurveTo((680, bottom), (430, bottom)); pen.closePath()
    pen.moveTo((stem_r, 95)); pen.lineTo((420, 95)); pen.qCurveTo((580, 95), (580, 350))
    pen.qCurveTo((580, 605), (420, 605)); pen.lineTo((stem_r, 605)); pen.closePath()
    # Two bars through the D, reaching past the stem on the left and past the bowl on the right.
    rect(pen, 60, 400, 760, 470)
    rect(pen, 60, 230, 760, 300)
    return pen.glyph()


def notdef():
    pen = TTGlyphPen(None)
    rect(pen, 50, 0, 450, 700)
    return pen.glyph()


def build(name):
    fb = FontBuilder(UPEM, isTTF=True)
    fb.setupGlyphOrder([".notdef", "space", "uni20C3"])
    fb.setupCharacterMap({0x20: "space", 0x20C3: "uni20C3"})
    fb.setupGlyf({".notdef": notdef(), "space": TTGlyphPen(None).glyph(), "uni20C3": dirham()})
    fb.setupHorizontalMetrics({".notdef": (500, 50), "space": (250, 0), "uni20C3": (820, 60)})
    fb.setupHorizontalHeader(ascent=ASC, descent=DESC)
    fb.setupNameTable({"familyName": name, "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=ASC, sTypoDescender=DESC, usWinAscent=ASC, usWinDescent=-DESC)
    fb.setupPost()
    return fb


if __name__ == "__main__":
    ttf = os.path.join(ROOT, "backend/assets/fonts/FiscenvoDirham.ttf")
    build("Fiscenvo Dirham").save(ttf)
    woff2 = os.path.join(ROOT, "web/static/fonts/dirham.woff2")
    os.makedirs(os.path.dirname(woff2), exist_ok=True)
    font = build("Fiscenvo Dirham").font
    font.flavor = "woff2"
    font.save(woff2)
    print(ttf, os.path.getsize(ttf), woff2, os.path.getsize(woff2), file=sys.stderr)
