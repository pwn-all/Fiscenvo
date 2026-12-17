# Third-party components

Components shipped with or used by Fiscenvo, besides the Rust crates and npm packages listed in
`backend/Cargo.lock` and `web/package-lock.json`.

| Component | Use | Licence |
| --------- | --- | ------- |
| [Tesseract.js](https://github.com/naptha/tesseract.js) and [tesseract.js-core](https://github.com/naptha/tesseract.js-core) | On-device OCR (WebAssembly) | Apache-2.0 |
| [tessdata `eng` model](https://github.com/tesseract-ocr/tessdata) via [@tesseract.js-data/eng](https://www.npmjs.com/package/@tesseract.js-data/eng) | OCR language model | Apache-2.0 (model), MIT (packaging) |
| [Google Sans Flex](https://github.com/googlefonts/google-sans-flex) via [@fontsource-variable/google-sans-flex](https://fontsource.org/fonts/google-sans-flex) | Interface typeface, self-hosted | SIL OFL 1.1 |
| [IBM Plex Sans Arabic](https://github.com/google/fonts/tree/main/ofl/ibmplexsansarabic) | Typeface of PDF invoices, embedded in the server | SIL OFL 1.1 |
| [krilla](https://github.com/LaurenzV/krilla) with [rustybuzz](https://github.com/harfbuzz/rustybuzz) and [unicode-bidi](https://github.com/servo/unicode-bidi) | PDF writing, Arabic shaping and bidirectional text | MIT / Apache-2.0 |
| [OpenPeppol PINT AE](https://docs.peppol.eu/poac/ae/) artefacts and [OASIS UBL 2.1](https://docs.oasis-open.org/ubl/os-UBL-2.1/) | Validation in CI (downloaded, not redistributed) | OpenPeppol / OASIS terms |
| [PostgreSQL](https://www.postgresql.org/) builds by [theseus-rs/postgresql-binaries](https://github.com/theseus-rs/postgresql-binaries) via [postgresql_embedded](https://github.com/theseus-rs/postgresql-embedded) | The database inside the downloads (local mode) | PostgreSQL License; crate Apache-2.0 / MIT |
