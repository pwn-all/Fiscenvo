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

## Downloads

Each release has one file per operating system that runs Fiscenvo on the user's own computer: download,
unpack, double-click. It brings its own PostgreSQL and the web app, keeps its data in the user's app-data
folder and opens in the browser at `http://localhost:<port>`; only that computer can open it until the owner
chooses otherwise ([OPERATIONS.md](OPERATIONS.md#local-mode)).

| File | For |
| ---- | --- |
| `fiscenvo-v<version>-windows-x86_64.zip` | Windows 10 or 11, 64-bit Intel or AMD (`fiscenvo.exe`), with Microsoft's Visual C++ runtime (below) |
| `fiscenvo-v<version>-macos-arm64.zip` | Mac with Apple silicon (M1 or later), macOS 15 or later |
| `fiscenvo-v<version>-macos-x86_64.zip` | Mac with an Intel processor, macOS 15 or later |
| `fiscenvo-v<version>-linux-x86_64.tar.gz` | Linux, 64-bit Intel or AMD, glibc 2.38 or later (Ubuntu 24.04, Debian 13, Fedora 39 or newer) |
| `fiscenvo-v<version>-linux-aarch64.tar.gz` | Linux on 64-bit ARM, glibc 2.39 or later (Ubuntu 24.04, Debian 13, Fedora 40 or newer) |

Each archive holds the program and a short `README.txt`, after `1.1.0-beta` also the licence and the list of the
components it uses. The same program runs as a server when `DATABASE_URL` is set, with the web app inside it (`WEB_DIR`
still overrides it).

**Windows: the Visual C++ runtime.** `fiscenvo.exe` and the PostgreSQL inside it need Microsoft's runtime library, which
a new computer may not have. If Windows says that `VCRUNTIME140.dll` was not found, or the window closes at once, install the
[Visual C++ Redistributable (x64)](https://aka.ms/vc14/vc_redist.x64.exe)
([Microsoft's page](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist)) and start Fiscenvo again.

**The beta.** `1.1.0-beta` is a pre-release on GitHub (the first public build was `0.1.0-beta.1`), for
trying Fiscenvo and reporting problems before a stable release. Keep your own backups (the data folder and
the in-app backup of each company, [OPERATIONS.md](OPERATIONS.md#backups-in-local-mode)); later versions
upgrade the data in place, and the notes of each release say what to do before and after.

**Other devices.** The owner can open the install to other devices in Settings → Preferences → Who can open
Fiscenvo, always over https: on the local network with the install's own certificate authority, or on the
internet behind the owner's own https tunnel or reverse proxy ([details](OPERATIONS.md#who-can-open-it)).
Security note: the certificate authority's key stays in the data folder (readable by the user only) and can
issue certificates that the devices which installed the authority trust. It is name-constrained to this
computer's own names and private network addresses, so even a stolen key cannot impersonate other websites to
them; remove the authority from a device when it no longer uses Fiscenvo.

### Opening a program that is not code-signed yet

The downloads are signed by the release workflow (the checksums below) but not yet by Apple or Microsoft,
so the operating system warns the first time:

- **macOS** (Gatekeeper): "fiscenvo cannot be opened because Apple cannot check it for malicious software".
  Open **System Settings → Privacy & Security**, find the message about `fiscenvo` and choose **Open Anyway**. In a
  terminal, `xattr -d com.apple.quarantine fiscenvo` does the same.
- **Windows** (SmartScreen): "Windows protected your PC". Choose **More info**, then **Run anyway**. The
  firewall may also ask whether Fiscenvo may accept connections: in local mode it needs none (it listens on
  this computer only), so allow private networks only if you open it to your network.
- **Linux**: nothing; run `./fiscenvo` as your normal user (not root).

Check the file before you open it (below): the warning says only that Apple or Microsoft do not know the
publisher.

**Adding operating-system signing later.** The archives are built by `.github/workflows/release.yml`, so
signing is one more step before the checksums are made, with the vendor's certificates in GitHub secrets:

- macOS: an Apple Developer ID Application certificate (Apple Developer Program), `codesign --options
  runtime --timestamp` on the program, then `xcrun notarytool submit --wait` on the zip. A bare program
  cannot carry a stapled ticket, so Gatekeeper checks it online the first time; a `.app` in a `.dmg` would
  also allow stapling.
- Windows: an Authenticode code-signing certificate (an OV or EV certificate on a hardware token, or
  Azure Trusted Signing), `signtool sign /fd sha256 /tr <timestamp server> /td sha256 fiscenvo.exe`.
  SmartScreen trusts a new certificate only after it has built a reputation; EV certificates start with more.

Signing changes the program's bytes, so the checksums and the program SHA-256 shown in the app are those of
the signed files.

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

The workflow `.github/workflows/release.yml` runs when the vendor pushes a tag `v<version>`. It checks that
the tag matches `backend/Cargo.toml`, builds the web app once, then on GitHub's own machines for each system
(Linux x86_64 and ARM64, macOS Apple silicon and Intel, Windows x86_64) builds the program with the web app
and PostgreSQL inside (cargo feature `desktop`) and the official build arguments, starts it once there, and builds the container
image from the `Dockerfile`. It attaches to the GitHub release (a pre-release for versions like
`1.1.0-beta`):

| File | Content |
| ---- | ------- |
| `fiscenvo-v<version>-<system>.zip` / `.tar.gz` | The [downloads](#downloads) above |
| `fiscenvo-v<version>-server-linux-x86_64` | The server program, taken out of the image (to compare with a server's Program SHA-256) |
| `fiscenvo-v<version>-image.tar.gz` | The container image (`docker load`) |
| `SHA256SUMS` | SHA-256 of every file above and, after `1.1.0-beta`, of the program inside each download |
| `SHA256SUMS.sigstore.json` | The signature of `SHA256SUMS` (Sigstore bundle) |

It also publishes the container image on the GitHub Container Registry as `ghcr.io/pwn-all/fiscenvo:<version>`
(for example `1.1.0-beta`, without the `v`) and `ghcr.io/pwn-all/fiscenvo:latest`, for linux/amd64 and
linux/arm64, signed the same way (`cosign sign`). The amd64 image is `fiscenvo-v<version>-image.tar.gz` above with
OCI labels added and the same layers, so its program is the `server-linux-x86_64` line of `SHA256SUMS`; the arm64
image is built from the same commit on GitHub's arm64 machines. `docker-compose.yml` runs `latest` by default
([GETTING-STARTED.md](GETTING-STARTED.md#docker-compose)).

**The PostgreSQL inside the downloads** comes from [theseus-rs/postgresql-binaries](https://github.com/theseus-rs/postgresql-binaries)
through the [postgresql_embedded](https://github.com/theseus-rs/postgresql-embedded) crate (Apache-2.0 or
MIT; PostgreSQL itself is under the PostgreSQL License). Its version is pinned in `backend/.cargo/config.toml`
and the SHA-256 of each system's archive in `backend/postgresql.sha256`; the workflow refuses to build when a
downloaded archive does not match. Moving to a new version means changing both files in a reviewed commit.

Signing is keyless ([Sigstore](https://www.sigstore.dev/), `cosign sign-blob`): GitHub gives the
workflow run a short-lived identity token, Sigstore issues a certificate for "the release workflow of
`pwn-all/Fiscenvo` at tag `v<version>`", and the signature is recorded in the public Rekor transparency
log. There is no long-lived signing key or secret to steal or rotate. The workflow verifies its own
signature with the command below before it publishes.

### Trying the build first

The same workflow can be run by hand (**Actions → Release → Run workflow**, or
`gh workflow run release.yml --repo pwn-all/Fiscenvo --ref main`). It builds every file the same way but
publishes nothing: the files are workflow artifacts (one per system, and `fiscenvo-v<version>-<commit>` with
all of them and `SHA256SUMS`), unsigned, named after the commit, and they say "Community build". Use it to see
that every system builds before tagging.

### Making a release (vendor)

1. Set the version in `backend/Cargo.toml` and `web/package.json` (then `cargo update -w`), merge to `main`,
   and wait for CI (its security job checks every API route with hostile input and fuzzes
   the import endpoints, 100 payloads each, and the parsers, 300 or more each).
2. Run the workflow by hand on `main` and check its artifacts (above).
3. Tag that commit `v<version>` and push the tag. The workflow publishes the release and the image on GHCR.
   The first time, check that the package `ghcr.io/pwn-all/fiscenvo` is public (its page on GitHub → Package
   settings → Danger Zone → Change visibility); its source label links it to the repository.
4. Deploy the hosted service from the release image ([HOSTING.md](HOSTING.md)).

## Verifying a release (users and auditors)

You need [cosign](https://docs.sigstore.dev/cosign/system_config/installation/) 3 or later (the version the workflow signs with) and
`sha256sum`. Download the release files into an empty folder, then:

```bash
V=v1.1.0-beta     # the release you check

# 1. The checksums were signed by the release workflow of pwn-all/Fiscenvo for this tag.
cosign verify-blob SHA256SUMS --bundle SHA256SUMS.sigstore.json \
  --certificate-identity "https://github.com/pwn-all/Fiscenvo/.github/workflows/release.yml@refs/tags/$V" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com

# 2. The files are the ones that were signed.
sha256sum -c SHA256SUMS --ignore-missing
```

Both must succeed (`Verified OK`, and `OK` for each file). On macOS without `sha256sum`, use
`shasum -a 256 -c SHA256SUMS --ignore-missing`; on Windows, `certutil -hashfile <file> SHA256` and compare
with the file's line. A download that passed is the signed program; **Settings → Preferences → About** then
shows **Official build** and the SHA-256 of the program you unpacked, which `SHA256SUMS` lists as `<folder>/fiscenvo`
(`fiscenvo.exe` on Windows; not yet in `1.1.0-beta`: there the check of the download is the proof).

Then check the server you use runs that program:

3. Open **Settings → Preferences → About** (or `GET /api/health`). It must say **Official build**, show
   the version of the release, and its **Program SHA-256** must equal the `fiscenvo-$V-server-linux-x86_64`
   line of `SHA256SUMS`.
4. With access to the host, check the file itself rather than what the program reports (a modified
   program could report anything):

   ```bash
   docker cp <app container>:/app/fiscenvo ./running && sha256sum running
   ```

   The result must equal the same line of `SHA256SUMS`.

On an arm64 server the program is another one and has no line in `SHA256SUMS`: check the signature of the image instead
([below](#the-container-image)).

For the vendor's hosted service, the vendor keeps the deployment record (release, image ID, date) as
evidence ([HOSTING.md](HOSTING.md#evidence-for-the-fta-and-auditors)).

### The container image

The image on GHCR carries a keyless signature from the same release workflow. Check it before you run it:

```bash
V=v1.1.0-beta     # the release you check

cosign verify "ghcr.io/pwn-all/fiscenvo:${V#v}" \
  --certificate-identity "https://github.com/pwn-all/Fiscenvo/.github/workflows/release.yml@refs/tags/$V" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

It must exit 0 and print the verified signature as JSON; `critical.image.docker-manifest-digest` in it is the
image's digest. To run exactly the image you checked, pin that digest in `.env`:
`FISCENVO_IMAGE=ghcr.io/pwn-all/fiscenvo@sha256:<digest>`. `latest` is signed too, but it moves to each new
release, so check the version you pin rather than `latest`.

To run a release without the registry: `gunzip -c fiscenvo-$V-image.tar.gz | docker load`, then set
`FISCENVO_IMAGE=fiscenvo:v1.1.0-beta` (the version you loaded) in `.env` and `docker compose up -d` (Compose uses the
loaded image instead of pulling one).
