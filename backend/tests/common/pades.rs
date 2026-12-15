//! A synthetic PAdES signature (shared by the fake UAE PASS in `tests/files.rs` and the unit and fuzz tests of
//! `src/uaepass.rs`): the document sent, then an incremental update with a signature dictionary whose CMS
//! (ETSI.CAdES.detached) carries the SHA-256 of the bytes its ByteRange covers, a certificate naming the signer, and a
//! signature timestamp token with its time. Nothing is really signed: no keys, placeholder signature values.

use sha2::Digest;

const SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
const CONTENT_TYPE: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x03];
const MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
const SIGNATURE_TIMESTAMP: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x10, 0x02, 0x0e];
const TST_INFO: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x10, 0x01, 0x04];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];

fn tlv(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let len = body.len().to_be_bytes();
    let skip = len.iter().take_while(|b| **b == 0).count();
    let mut out = vec![tag];
    if body.len() < 0x80 {
        out.push(body.len() as u8);
    } else {
        out.push(0x80 | (len.len() - skip) as u8);
        out.extend(&len[skip..]);
    }
    out.extend(body);
    out
}

fn oid(o: &[u8]) -> Vec<u8> {
    tlv(0x06, &[o])
}

fn attribute(o: &[u8], value: &[u8]) -> Vec<u8> {
    tlv(0x30, &[&oid(o), &tlv(0x31, &[value])])
}

fn name(cn: &str) -> Vec<u8> {
    tlv(0x30, &[&tlv(0x31, &[&tlv(0x30, &[&oid(COMMON_NAME), &tlv(0x0c, &[cn.as_bytes()])])])])
}

fn signed_data(encapsulated: &[u8], certificates: &[u8], signer: &[u8]) -> Vec<u8> {
    let certificates = if certificates.is_empty() { vec![] } else { tlv(0xa0, &[certificates]) };
    let sd = tlv(
        0x30,
        &[
            &tlv(0x02, &[&[1]]),
            &tlv(0x31, &[&tlv(0x30, &[&oid(SHA256)])]),
            encapsulated,
            &certificates,
            &tlv(0x31, &[signer]),
        ],
    );
    tlv(0x30, &[&oid(SIGNED_DATA), &tlv(0xa0, &[&sd])])
}

/// `original` with a signature by `signer` added, timestamped at `time` (a GeneralizedTime, `20261214093000Z`).
pub fn pades(original: &[u8], signer: &str, time: &str) -> Vec<u8> {
    const HEX: usize = 8192; // the room left for the CMS, padded with zeros as signing tools do
    let open = "\n4 0 obj\n<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /ETSI.CAdES.detached /ByteRange [";
    let close = "] /Contents ";
    let tail = b" /M (D:20261214093000Z) >>\nendobj\n%%EOF\n";
    let b = original.len() + open.len() + 43 + close.len(); // four ten-digit numbers and three spaces
    let c = b + HEX + 2;
    let mut head = original.to_vec();
    head.extend(format!("{open}{:010} {b:010} {c:010} {:010}{close}", 0, tail.len()).as_bytes());
    assert_eq!(head.len(), b);
    let digest = sha2::Sha256::new().chain_update(&head).chain_update(tail).finalize();

    let (issuer, serial) = (name("Test Issuing CA"), tlv(0x02, &[&[0x01, 0x23]]));
    let algorithm = tlv(0x30, &[&oid(ECDSA_SHA256)]);
    let tbs =
        tlv(0x30, &[&tlv(0xa0, &[&tlv(0x02, &[&[2]])]), &serial, &algorithm, &issuer, &tlv(0x30, &[]), &name(signer)]);
    let certificate = tlv(0x30, &[&tbs, &algorithm, &tlv(0x03, &[&[0]])]);
    let info = tlv(
        0x30,
        &[
            &tlv(0x02, &[&[1]]),
            &oid(&[0x2a, 0x03]),
            &tlv(0x30, &[]),
            &tlv(0x02, &[&[7]]),
            &tlv(0x18, &[time.as_bytes()]),
        ],
    );
    let tst_content = tlv(0x30, &[&oid(TST_INFO), &tlv(0xa0, &[&tlv(0x04, &[&info])])]);
    let token = signed_data(&tst_content, &[], &tlv(0x30, &[&tlv(0x02, &[&[1]])]));
    let signer_info = tlv(
        0x30,
        &[
            &tlv(0x02, &[&[1]]),
            &tlv(0x30, &[&issuer, &serial]),
            &tlv(0x30, &[&oid(SHA256)]),
            &tlv(0xa0, &[&attribute(CONTENT_TYPE, &oid(DATA)), &attribute(MESSAGE_DIGEST, &tlv(0x04, &[&digest]))]),
            &algorithm,
            &tlv(0x04, &[&[0; 64]]),
            &tlv(0xa1, &[&attribute(SIGNATURE_TIMESTAMP, &token)]),
        ],
    );
    let cms = signed_data(&tlv(0x30, &[&oid(DATA)]), &certificate, &signer_info);
    let hex: String = cms.iter().map(|b| format!("{b:02X}")).collect();
    assert!(hex.len() <= HEX);
    let mut out = head;
    out.push(b'<');
    out.extend(format!("{hex:0<HEX$}").as_bytes());
    out.push(b'>');
    out.extend(tail);
    out
}
