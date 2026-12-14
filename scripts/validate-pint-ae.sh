#!/usr/bin/env bash
# Validates the e-invoices this project generates against the official artefacts:
#   1. OASIS UBL 2.1 XML Schema (element order and types)
#   2. OpenPeppol PINT AE 1.0.5 Schematron (business rules, UAE jurisdiction rules), and the PINT AE
#      Self-Billing 1.0.5 Schematron for self-billed documents
# The documents are `pint_ae::tests::samples` (one per scenario) and `pint_ae::tests::matrix` (every combination of
# transaction type flags with every tax category that the pre-issue check accepts: whatever `check` lets through,
# the Schematron must accept too).
# `--fetch` only downloads and unpacks the artefacts (scripts/codelists.sh reads them).
# Requires: java (17+), xmllint, curl, unzip, sha256sum, python3, cargo.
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
if [ "${1:-}" = "--fetch" ]; then exit 0; fi

rm -rf "$OUT"
PINT_AE_OUT="$OUT/all" cargo test --quiet --manifest-path "$ROOT/backend/Cargo.toml" --lib pint_ae::tests::write_samples >/dev/null

# One folder per specification and root element, so each validator runs once over a folder (one JVM per
# Schematron instead of one per document).
for xml in "$OUT"/all/*.xml; do
  if grep -q "<CreditNote " "$xml"; then kind=creditnote; else kind=invoice; fi
  if grep -q "selfbilling-1@ae-1" "$xml"; then spec=pint-sb; else spec=pint; fi
  mkdir -p "$OUT/doc/$spec.$kind"
  mv "$xml" "$OUT/doc/$spec.$kind/"
done
for group in "$OUT"/doc/*; do
  g="$(basename "$group")"; spec="${g%.*}"; kind="${g#*.}"
  if [ "$kind" = creditnote ]; then xsd=UBL-CreditNote-2.1.xsd; else xsd=UBL-Invoice-2.1.xsd; fi
  # Each file "validates" or gets its errors, prefixed with its path.
  xmllint --noout --schema "$CACHE/ubl/xsd/maindoc/$xsd" "$group"/*.xml 2>"$OUT/$g.xsd.log" || true
  for sch in PINT-UBL-validation-preprocessed PINT-jurisdiction-aligned-rules; do
    mkdir -p "$OUT/svrl/$g/$sch"
    java -jar "$CACHE/saxon.jar" -s:"$group" -xsl:"$CACHE/$spec/trn-$kind/schematron/$sch.xslt" -o:"$OUT/svrl/$g/$sch" 2>/dev/null
  done
done

# Prints "ok"/"FAIL" per sample (matrix documents only when they fail) with each fatal assertion as
# "[rule-id] message"; fails when any document does.
python3 -I - "$OUT" "$PINT_VERSION" <<'EOF'
import os, re, sys
out, version = sys.argv[1], sys.argv[2]
failed = checked = matrix = 0
for g in sorted(os.listdir(f"{out}/doc")):
    log = open(f"{out}/{g}.xsd.log", encoding="utf-8").read().splitlines()
    for name in sorted(os.listdir(f"{out}/doc/{g}")):
        path = f"{out}/doc/{g}/{name}"
        xsd = [l for l in log if l.startswith(path + ":")]
        if not any(l == f"{path} validates" for l in log) and not xsd:
            xsd = [f"{path}: not validated"]
        msgs = []
        for sch in ("PINT-UBL-validation-preprocessed", "PINT-jurisdiction-aligned-rules"):
            try:
                s = open(f"{out}/svrl/{g}/{sch}/{name}", encoding="utf-8").read()
            except FileNotFoundError:
                msgs.append(f"{sch}: no report")
                continue
            for a in re.findall(r"<svrl:failed-assert(.*?)</svrl:failed-assert>", s, re.S):
                if 'flag="fatal"' in a:
                    msgs.append(re.sub(r"\s+", " ", re.search(r"<svrl:text>(.*?)</svrl:text>", a, re.S).group(1)).strip())
        checked += 1
        is_matrix = name.startswith("matrix-")
        matrix += is_matrix
        if xsd or msgs:
            failed += 1
            print(f"FAIL  {name}  ({'UBL 2.1 XSD' if xsd else 'PINT AE ' + version + ' Schematron'})")
            for m in xsd + msgs:
                print(f"      {m}")
        elif not is_matrix:
            print(f"ok    {name}")
print(f"{checked} documents ({checked - matrix} samples, {matrix} flag and category combinations), {failed} failed")
sys.exit(1 if failed else 0)
EOF
