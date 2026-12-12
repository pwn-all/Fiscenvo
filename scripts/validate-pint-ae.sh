#!/usr/bin/env bash
# Validates the e-invoices this project generates against the official artefacts:
#   1. OASIS UBL 2.1 XML Schema (element order and types)
#   2. OpenPeppol PINT AE 1.0.5 Schematron (business rules, UAE jurisdiction rules), and the PINT AE
#      Self-Billing 1.0.5 Schematron for self-billed documents
# Requires: java (17+), xmllint, curl, unzip, sha256sum, cargo.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CACHE="${PINT_AE_CACHE:-$ROOT/.cache/pint-ae}"
OUT="$CACHE/out"
PINT_VERSION="1.0.5"
mkdir -p "$CACHE"

# Downloads land under a temporary name and are checked against pinned SHA-256 sums on every run, so a
# truncated or altered file is never cached, unpacked or run (the jar's sum matches Maven Central's SHA-1).
fetch() {
  local f="$CACHE/$2"
  if [ ! -f "$f" ]; then curl -fsSL --retry 5 -o "$f.tmp" "$1" && mv "$f.tmp" "$f"; fi
  if ! echo "$3  $f" | sha256sum -c --quiet - >/dev/null 2>&1; then
    rm -f "$f"; echo "Checksum mismatch for $1 (removed; run again)" >&2; exit 1
  fi
}
fetch "https://repo1.maven.org/maven2/net/sf/saxon/Saxon-HE/10.9/Saxon-HE-10.9.jar" saxon.jar \
  491d8edf4ec811d15c2b2417b007218b9b938f15e4dfbad004025beb4e70e960
fetch "https://docs.peppol.eu/poac/ae/v$PINT_VERSION/pint-ae/resources.zip" pint-ae.zip \
  93197ec3f64e644a71ca0753e830a99f859054797d149556970e1e1c1741fbb9
fetch "https://docs.peppol.eu/poac/ae/v$PINT_VERSION/pint-ae-sb/resources.zip" pint-ae-sb.zip \
  27041c5076da1b436a77b1171afc065c1f3cfbbe588869018c3f7f259db5c2a9
fetch "https://docs.oasis-open.org/ubl/os-UBL-2.1/UBL-2.1.zip" ubl.zip \
  60b80d76394a8a2add90723ecb8e0e2e9d826775de9749df37a72d60703f86ed
unpack() { [ -d "$CACHE/$2" ] || { rm -rf "$CACHE/$2.tmp" && unzip -q "$CACHE/$1" -d "$CACHE/$2.tmp" && mv "$CACHE/$2.tmp" "$CACHE/$2"; }; }
unpack pint-ae.zip pint
unpack pint-ae-sb.zip pint-sb
unpack ubl.zip ubl

rm -rf "$OUT"
PINT_AE_OUT="$OUT" cargo test --quiet --manifest-path "$ROOT/backend/Cargo.toml" --lib pint_ae::tests::write_samples >/dev/null

status=0
for xml in "$OUT"/*.xml; do
  if grep -q "<CreditNote " "$xml"; then kind=creditnote; xsd=UBL-CreditNote-2.1.xsd; else kind=invoice; xsd=UBL-Invoice-2.1.xsd; fi
  name="$(basename "$xml")"
  if grep -q "selfbilling-1@ae-1" "$xml"; then pint="$CACHE/pint-sb"; else pint="$CACHE/pint"; fi
  if ! xmllint --noout --schema "$CACHE/ubl/xsd/maindoc/$xsd" "$xml" 2>"$OUT/xsd.log"; then
    echo "FAIL  $name  (UBL 2.1 XSD)"; sed 's/^/      /' "$OUT/xsd.log"; status=1; continue
  fi
  fatal=0
  for sch in PINT-UBL-validation-preprocessed PINT-jurisdiction-aligned-rules; do
    svrl="$OUT/${name%.xml}.$sch.svrl"
    java -jar "$CACHE/saxon.jar" -s:"$xml" -xsl:"$pint/trn-$kind/schematron/$sch.xslt" -o:"$svrl" 2>/dev/null
    # Print each fatal assertion as "[rule-id] message".
    msgs="$(python3 -I -c '
import re,sys
s=open(sys.argv[1],encoding="utf-8").read()
for a in re.findall(r"<svrl:failed-assert(.*?)</svrl:failed-assert>",s,re.S):
    if "flag=\"fatal\"" in a:
        print(re.sub(r"\s+"," ",re.search(r"<svrl:text>(.*?)</svrl:text>",a,re.S).group(1)).strip())
' "$svrl")"
    if [ -n "$msgs" ]; then fatal=1; echo "$msgs" | sed "s/^/      /"; fi
  done
  if [ "$fatal" = 1 ]; then echo "FAIL  $name  (PINT AE $PINT_VERSION Schematron)"; status=1; else echo "ok    $name"; fi
done
exit $status
