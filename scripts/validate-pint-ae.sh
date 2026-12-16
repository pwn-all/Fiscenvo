#!/usr/bin/env bash
# Validates the e-invoices this project generates against the official artefacts of each PINT AE release it supports,
# the current one and the previous one (backend/src/pint_ae.rs `VERSIONS`, docs/E-INVOICING.md "PINT AE versions"):
#   1. OASIS UBL 2.1 XML Schema (element order and types)
#   2. OpenPeppol PINT AE Schematron (business rules, UAE jurisdiction rules), and the PINT AE Self-Billing Schematron
#      of the same release for self-billed documents
# The documents are `pint_ae::tests::samples_in` (one per scenario) and `pint_ae::tests::matrix_in` (every combination
# of transaction type flags with every tax category that the pre-issue check accepts: whatever `check` lets through,
# the Schematron must accept too), each issued under the release it is validated against.
# `--fetch` only downloads and unpacks the artefacts (scripts/codelists.sh reads the current release's).
# Requires: java (17+), xmllint, curl, unzip, sha256sum, python3, cargo.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CACHE="${PINT_AE_CACHE:-$ROOT/.cache/pint-ae}"
OUT="$CACHE/out"
# The releases, current first (as `VERSIONS`), each with the SHA-256 of its billing and self-billing resources.zip. A new
# release goes on top and the oldest line goes.
RELEASES=(
  "1.0.5 93197ec3f64e644a71ca0753e830a99f859054797d149556970e1e1c1741fbb9 27041c5076da1b436a77b1171afc065c1f3cfbbe588869018c3f7f259db5c2a9"
  "1.0.4 1e8b0bd595c672ac9d6fc886ddd0eb8027cb39a1d26bebdcb1ada37b7eee491f 7e6e58f120132dd2d2a6acf21b4a9318f0d07f2685c30ff282fae0e2a6613d15"
)
mkdir -p "$CACHE"

# Downloads land under a temporary name and are checked against pinned SHA-256 sums on every run, so a truncated or
# altered file is never cached, unpacked or run (the jar's sum matches Maven Central's SHA-1). The URLs are tried in
# order until one gives the pinned file.
fetch() {
  local f="$CACHE/$1" sum="$2" url
  shift 2
  for url in "$@"; do
    if [ ! -f "$f" ]; then
      curl -fsSL --retry 5 --retry-all-errors --retry-delay 3 -o "$f.tmp" "$url" || { rm -f "$f.tmp"; continue; }
      mv "$f.tmp" "$f"
    fi
    if echo "$sum  $f" | sha256sum -c --quiet - >/dev/null 2>&1; then return; fi
    rm -f "$f"
  done
  echo "No download of $1 matches its pinned checksum (tried $*)" >&2
  exit 1
}
unpack() { [ -d "$CACHE/$2" ] || { rm -rf "$CACHE/$2.tmp" && unzip -q "$CACHE/$1" -d "$CACHE/$2.tmp" && mv "$CACHE/$2.tmp" "$CACHE/$2"; }; }
fetch saxon.jar 491d8edf4ec811d15c2b2417b007218b9b938f15e4dfbad004025beb4e70e960 \
  "https://repo1.maven.org/maven2/net/sf/saxon/Saxon-HE/10.9/Saxon-HE-10.9.jar" \
  "https://maven-central.storage-download.googleapis.com/maven2/net/sf/saxon/Saxon-HE/10.9/Saxon-HE-10.9.jar"
fetch ubl.zip 60b80d76394a8a2add90723ecb8e0e2e9d826775de9749df37a72d60703f86ed \
  "https://docs.oasis-open.org/ubl/os-UBL-2.1/UBL-2.1.zip"
unpack ubl.zip ubl
for release in "${RELEASES[@]}"; do
  read -r v billing selfbilling <<<"$release"
  # A release is published under v<version>/ once the next one is out; until then (1.0.4 today) only at the
  # specification's unversioned home, which the pinned sum tells apart from a newer release.
  for spec in pint-ae pint-ae-sb; do
    sum="$billing"; [ "$spec" = pint-ae ] || sum="$selfbilling"
    fetch "$spec-$v.zip" "$sum" "https://docs.peppol.eu/poac/ae/v$v/$spec/resources.zip" \
      "https://docs.peppol.eu/poac/ae/$spec/resources.zip"
  done
  unpack "pint-ae-$v.zip" "pint-$v"
  unpack "pint-ae-sb-$v.zip" "pint-sb-$v"
done
if [ "${1:-}" = "--fetch" ]; then exit 0; fi

rm -rf "$OUT"
PINT_AE_OUT="$OUT/all" cargo test --quiet --manifest-path "$ROOT/backend/Cargo.toml" --lib pint_ae::tests::write_samples >/dev/null

status=0
for release in "${RELEASES[@]}"; do
  read -r v _ <<<"$release"
  run="$OUT/$v"
  # One folder per specification and root element, so each validator runs once over a folder (one JVM per
  # Schematron instead of one per document).
  for xml in "$OUT/all/$v"/*.xml; do
    if grep -q "<CreditNote " "$xml"; then kind=creditnote; else kind=invoice; fi
    if grep -q "selfbilling-1@ae-1" "$xml"; then spec=pint-sb; else spec=pint; fi
    mkdir -p "$run/doc/$spec.$kind"
    mv "$xml" "$run/doc/$spec.$kind/"
  done
  for group in "$run"/doc/*; do
    g="$(basename "$group")"; spec="${g%.*}"; kind="${g#*.}"
    if [ "$kind" = creditnote ]; then xsd=UBL-CreditNote-2.1.xsd; else xsd=UBL-Invoice-2.1.xsd; fi
    # Each file "validates" or gets its errors, prefixed with its path.
    xmllint --noout --schema "$CACHE/ubl/xsd/maindoc/$xsd" "$group"/*.xml 2>"$run/$g.xsd.log" || true
    for sch in PINT-UBL-validation-preprocessed PINT-jurisdiction-aligned-rules; do
      mkdir -p "$run/svrl/$g/$sch"
      java -jar "$CACHE/saxon.jar" -s:"$group" -xsl:"$CACHE/$spec-$v/trn-$kind/schematron/$sch.xslt" -o:"$run/svrl/$g/$sch" 2>/dev/null
    done
  done

  # Prints "ok"/"FAIL" per sample (matrix documents only when they fail) with each fatal assertion as
  # "[rule-id] message", then the release's count; fails when any document does.
  python3 -I - "$run" "$v" <<'EOF' || status=1
import os, re, sys
out, version = sys.argv[1], sys.argv[2]
failed = checked = matrix = 0
print(f"PINT AE {version}")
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
print(f"PINT AE {version}: {checked} documents ({checked - matrix} samples, {matrix} flag and category combinations), {failed} failed")
sys.exit(1 if failed else 0)
EOF
done
exit $status
