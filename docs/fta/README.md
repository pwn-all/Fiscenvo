# FTA Tax Accounting Software certification: answer pack

This folder holds Fiscenvo's answers to the Federal Tax Authority's certification of tax accounting
software, and the evidence for them. It describes the product only. Company items (licence, financial
statements, reference letters, contacts, support centres) are not in this repository.

| File | Content |
| ---- | ------- |
| [checklist.md](checklist.md) | Every item of the self-review checklist (Appendix 2 of the guidelines), with the answer, how Fiscenvo meets it, and where to see it: manual section, document, screen and test. It ends with the **gaps**. |
| [test-cases.md](test-cases.md) | Every test case of Appendix 6 of the guidelines: the steps in Fiscenvo, the expected result, the evidence files and the screens. |
| [requirements.md](requirements.md) | The Requirements Document line by line: the VAT and Excise return box mapping (Appendices 7 and 8), the key data elements (Appendices 1 and 2), each requirement of sections 3 to 5, and the findings. |
| `backend/tests/fta_evidence.rs` | The evidence generator: books a new sample company through the API and writes the files the test cases ask for, with a `manifest.md`. |
| `scripts/fta-screens.mjs` | Takes the screenshots listed in [test-cases.md](test-cases.md#screens) on a running server. |

## Sources

| Source | Used for |
| ------ | -------- |
| FTA, *Certification Guidelines for Tax Accounting Software Providers*, September 2017 (tax.gov.ae): Appendix 2 "Self-Review Checklist" (pp. 12–18) and Appendix 6 "Test Cases" (pp. 28–30) | The questions and test cases, quoted verbatim |
| FTA, *Certification Application Forms for Tax Accounting Software Providers*, September 2017 | The same checklist as a form (pp. 8–14) |
| FTA, *Requirements Document for Tax Accounting Software*, October 2017 ("RD" below): section 3 (principles and controls), section 5 (VAT return file), Appendices 1–8 | What each checklist item refers to |

All three were read on 11 and 12 December 2026. The guidelines refer to the tax codes of "Appendix 1
and/or Appendix 2" of the RD; in the published RD they are in Appendices 3 (VAT) and 4 (excise). The
guidelines' references follow an earlier numbering of the RD.

## How to use it

1. **Check the product version.** The pack describes version `1.0.1-beta`. The accredited product
   is the official signed release and the vendor's hosted service ([RELEASES.md](../RELEASES.md),
   [HOSTING.md](../HOSTING.md)); a community build is not.
2. **Regenerate the evidence** from a fresh sample company (about ten seconds after the build):

   ```bash
   cd backend
   DATABASE_URL_TEST=postgres://… FTA_EVIDENCE_DIR=/path/to/fta-evidence \
     cargo test --test it -- --ignored fta_evidence::
   ```

   The generator is one module of the combined integration test program `it` (`tests/it/main.rs`).

   The directory then holds the VAT and Excise FAF, the VAT return files, invoice PDFs and PINT AE XML,
   the period-lock, access-control and input-validation records, the amendment history, the backup and
   restore report, the audit log and `manifest.md`, which names the test case each file answers. Build
   it from the release commit so that `build.json` and the FAF `ProductVersion` name the release.
3. **Take the screenshots** on a server that runs the release, signed in as an owner of a company
   with data in the period (the sample company of step 2 is in the test database, not on a server):

   ```bash
   FTA_URL=https://… FTA_EMAIL=… FTA_PASSWORD=… FTA_TOTP_SECRET=… \
   FTA_PERIOD_FROM=2026-10-01 FTA_PERIOD_TO=2026-12-31 node scripts/fta-screens.mjs
   ```

4. **Read the gaps** at the end of [checklist.md](checklist.md#gaps) and decide, for each, whether to
   close it before applying or to state it in the remarks column of the form, as the form asks ("If no,
   please describe the area(s) of non-compliance and state the reason(s)").
5. **When the FTA sends its test data** (the guidelines ask for "a copy of the FAF generated using the
   test data in Appendix 6"; the data is not published; the vendor asked the FTA for it on 15 December 2026,
   [Gap 14](checklist.md#gaps)), book it the way `backend/tests/fta_faf.rs` books the equivalent data, and
   compare the file with the FTA's expected output ([FAF.md → FTA test data](../FAF.md#fta-test-data)).
