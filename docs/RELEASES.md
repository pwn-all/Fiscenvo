# Official builds and signed releases

Fiscenvo is open source: anyone can build it, change it and run it. The FTA asks accredited tax
accounting software to restrict changes to its processing logic to the vendor (Requirements Document
for Tax Accounting Software, 2017, section 3.2.2, "Processing Logic"). For an open-source product that
means:

- **The accredited product is the vendor's official signed release and the vendor's hosted service**
  ([HOSTING.md](HOSTING.md)), both built from a tagged commit by the release workflow of
  `pwn-all/Fiscenvo`.
- **Self-built or modified copies are community builds.** They are not the accredited product, even
  when built from the same source, and they say so in the app.

Only the vendor can publish an official release: releases are made by the repository's release workflow,
signed with the workflow's identity, and the repository's write access is the vendor's.

## Build identity

Every build carries:

| Item | Source |
| ---- | ------ |
| Version | `version` in `backend/Cargo.toml` (semantic versioning); the release tag is `v<version>` |
| Commit | `FISCENVO_COMMIT` at build time: the release workflow sets the full git commit id |
| Build date | `FISCENVO_BUILD_DATE` at build time (UTC) |
| Official build | `FISCENVO_OFFICIAL_BUILD=1`, set only by the release workflow; anything else is a community build |
| Program SHA-256 | computed by the running server from its own program file |

The commit, date and flag are passed to the compiler as environment variables (in Docker as build
arguments of the `Dockerfile`). A plain `cargo build` or `docker compose build` leaves them empty and
reports itself as a community build.

Where you see it:

- **Settings → Preferences → About**: version, "Official build" or "Community build", commit, build date
  and the program SHA-256.
- **`GET /api/health`** (public, like the version before it):

  ```json
  "build": {
    "version": "0.1.0",
    "commit": "<64-character git commit id>",
    "built": "2026-12-11T10:00:00Z",
    "official": true,
    "product": "Fiscenvo 0.1.0 (official build 1a2b3c4d5e6f)",
    "binary_sha256": "<sha-256 of the running program>"
  }
  ```

- **FTA Audit File**: the `ProductVersion` field of the company table is the `product` text above.
- **PDF copies** (invoices, reports, bundles): the document's Creator metadata is the `product` text.
- **Backups and tax-return files**: the `generator` field is the `product` text.
- **Server log**: the start-up line `Fiscenvo 0.1.0 (official build …) listening on …`.

The "official" flag is a label: a modified build could set it too. The proof is the program checksum
matching the signed checksums of a release, below.

## What a release contains

The workflow `.github/workflows/release.yml` runs when the vendor pushes a tag `v<version>`. It checks
that the tag matches `backend/Cargo.toml`, builds the container image from the `Dockerfile` with the
official build arguments, and attaches to the GitHub release:

| File | Content |
| ---- | ------- |
| `fiscenvo-v<version>-linux-x86_64` | The server program, taken out of the image |
| `fiscenvo-v<version>-web.tar.gz` | The web app bundle (served from `WEB_DIR`) |
| `fiscenvo-v<version>-image.tar.gz` | The container image (`docker load`), which contains the same program and bundle |
| `SHA256SUMS` | SHA-256 of the three files |
| `SHA256SUMS.sigstore.json` | The signature of `SHA256SUMS` (Sigstore bundle) |

Signing is keyless ([Sigstore](https://www.sigstore.dev/), `cosign sign-blob`): GitHub gives the
workflow run a short-lived identity token, Sigstore issues a certificate for "the release workflow of
`pwn-all/Fiscenvo` at tag `v<version>`", and the signature is recorded in the public Rekor transparency
log. There is no long-lived signing key or secret to steal or rotate. The workflow verifies its own
signature with the command below before it publishes.

### Making a release (vendor)

1. Set the version in `backend/Cargo.toml` (and `web/package.json`), merge to `main`, and wait for CI.
2. Tag that commit `v<version>` and push the tag. The workflow publishes the release.
3. Deploy the hosted service from the release image ([HOSTING.md](HOSTING.md)).

## Verifying a release (users and auditors)

You need [cosign](https://docs.sigstore.dev/cosign/system_config/installation/) 3 or later (the version the workflow signs with) and
`sha256sum`. Download the release files into an empty folder, then:

```bash
V=v0.1.0   # the release you check

# 1. The checksums were signed by the release workflow of pwn-all/Fiscenvo for this tag.
cosign verify-blob SHA256SUMS --bundle SHA256SUMS.sigstore.json \
  --certificate-identity "https://github.com/pwn-all/Fiscenvo/.github/workflows/release.yml@refs/tags/$V" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com

# 2. The files are the ones that were signed.
sha256sum -c SHA256SUMS --ignore-missing
```

Both must succeed (`Verified OK`, and `OK` for each file). Then check the server you use runs that
program:

3. Open **Settings → Preferences → About** (or `GET /api/health`). It must say **Official build**, show
   the version of the release, and its **Program SHA-256** must equal the `fiscenvo-$V-linux-x86_64`
   line of `SHA256SUMS`.
4. With access to the host, check the file itself rather than what the program reports (a modified
   program could report anything):

   ```bash
   docker cp <app container>:/app/fiscenvo ./running && sha256sum running
   ```

   The result must equal the same line of `SHA256SUMS`.

For the vendor's hosted service, the vendor keeps the deployment record (release, image ID, date) as
evidence ([HOSTING.md](HOSTING.md#evidence-for-the-fta-and-auditors)).

To run a release yourself: `gunzip -c fiscenvo-$V-image.tar.gz | docker load`, then set
`FISCENVO_IMAGE=fiscenvo:$V` in `.env` and `docker compose up -d` (Compose uses the loaded image instead of
building one).
