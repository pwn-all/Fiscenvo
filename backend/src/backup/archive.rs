//! The container of a full backup (docs/BACKUP.md): independent AES-256 zip parts (WinZip AE-2, opened by
//! 7-Zip, WinZip and Keka with the backup password) and the manifest every part carries, with an HMAC.
//!
//! Synchronous (files, compression, Argon2id): callers run it on blocking threads.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;
use zip::write::FileOptions;
use zip::{AesMode, CompressionMethod, ZipArchive, ZipWriter};

use crate::crypto::{self, KdfParams, Secret32};

pub const FORMAT: &str = "fiscenvo/full-backup";
pub const VERSION: u32 = 2;
pub const MANIFEST: &str = "manifest.json";
/// Largest manifest read back (about 300,000 entries).
const MANIFEST_MAX: u64 = 64 * 1024 * 1024;

/// One file in the backup: which part holds it, its size and SHA-256 (hex).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub part: u32,
    pub size: u64,
    pub sha256: String,
}

/// Argon2id parameters and salt of the manifest's HMAC key.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Kdf {
    pub alg: String,
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
    pub salt: String,
}

/// Something deliberately left out of the backup, and why (shown before a restore).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Excluded {
    pub what: String,
    pub group: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub export_id: Uuid,
    pub exported_at: String,
    pub generator: String,
    /// Highest database migration of the exporting server: a restore needs at least the same.
    pub schema: i64,
    pub company_id: Uuid,
    pub company_name: String,
    pub parts: u32,
    /// Rows per table.
    pub tables: BTreeMap<String, u64>,
    pub files: u64,
    pub entries: Vec<Entry>,
    pub excluded: Vec<Excluded>,
    pub kdf: Kdf,
}

/// Why a set of uploaded parts cannot be restored: a code for the UI and a detail (a part number or an
/// entry name, never business data).
#[derive(Debug, PartialEq)]
pub struct Refusal {
    pub code: &'static str,
    pub detail: String,
}

fn refuse(code: &'static str, detail: impl Into<String>) -> Refusal {
    Refusal { code, detail: detail.into() }
}

pub fn sha256_hex(data: &[u8]) -> String {
    crypto::hex(&crypto::sha256(data))
}

/// The HMAC key: Argon2id of the backup password (parameters capped, so a crafted file cannot make the
/// server spend unbounded memory), then HKDF.
fn mac_key(password: &str, kdf: &Kdf) -> Result<Secret32, Refusal> {
    let salt =
        crypto::b64u_decode(&kdf.salt).filter(|s| s.len() >= 16).ok_or_else(|| refuse("manifest_altered", ""))?;
    let ok = kdf.alg == "argon2id"
        && (8..=1 << 20).contains(&kdf.m_kib)
        && (1..=10).contains(&kdf.t)
        && (1..=8).contains(&kdf.p);
    if !ok {
        return Err(refuse("manifest_altered", ""));
    }
    let params = KdfParams { m_kib: kdf.m_kib, t: kdf.t, p: kdf.p };
    let keys = crypto::derive_password_keys(password, &salt, params);
    Ok(crypto::hkdf32(keys.kek.as_ref(), b"", b"fiscenvo/backup-manifest/v1"))
}

fn mac(key: &[u8; 32], body: &[u8]) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    m.update(body);
    m
}

pub fn new_kdf(params: KdfParams) -> Kdf {
    Kdf {
        alg: "argon2id".into(),
        m_kib: params.m_kib,
        t: params.t,
        p: params.p,
        salt: crypto::b64u(&crypto::random_bytes::<16>()),
    }
}

/// `manifest.json`: `{"manifest": {…}, "hmac": "<hex HMAC-SHA256 of the manifest's exact bytes>"}`.
pub fn sign(m: &Manifest, password: &str) -> Result<Vec<u8>, Refusal> {
    let body = serde_json::to_string(m).expect("manifests serialise");
    let tag = mac(&*mac_key(password, &m.kdf)?, body.as_bytes()).finalize().into_bytes();
    Ok(format!("{{\"manifest\":{body},\"hmac\":\"{}\"}}", crypto::hex(&tag)).into_bytes())
}

/// Parses `manifest.json` and checks its HMAC with the password.
pub fn open_signed(bytes: &[u8], password: &str) -> Result<Manifest, Refusal> {
    #[derive(Deserialize)]
    struct Signed<'a> {
        #[serde(borrow)]
        manifest: &'a RawValue,
        hmac: String,
    }
    let signed: Signed = serde_json::from_slice(bytes).map_err(|_| refuse("manifest_altered", ""))?;
    let body = signed.manifest.get();
    let head: serde_json::Value = serde_json::from_str(body).map_err(|_| refuse("manifest_altered", ""))?;
    if head["format"] != FORMAT {
        return Err(refuse("not_a_backup", ""));
    }
    if head["version"].as_u64().is_none_or(|v| v > u64::from(VERSION)) {
        return Err(refuse("newer_version", ""));
    }
    let m: Manifest = serde_json::from_value(head).map_err(|_| refuse("manifest_altered", ""))?;
    let tag = data_encoding::HEXLOWER.decode(signed.hmac.as_bytes()).map_err(|_| refuse("manifest_altered", ""))?;
    mac(&*mac_key(password, &m.kdf)?, body.as_bytes())
        .verify_slice(&tag)
        .map_err(|_| refuse("manifest_altered", ""))?;
    Ok(m)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Deflate, then AES-256 (AE-2: an HMAC-SHA1 per entry instead of a CRC).
fn options(password: &str) -> FileOptions<'_, 'static, ()> {
    FileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .with_aes_encryption(AesMode::Aes256, password)
}

/// Writes entries into parts of about `limit` bytes each. A new part starts when the next entry would
/// pass the limit, so an entry never spans parts (one larger than the limit gets a part of its own).
/// Parts stay open until `finish` writes the manifest, which only then knows every entry, into each.
pub struct PartsWriter {
    dir: PathBuf,
    limit: u64,
    password: Zeroizing<String>,
    /// Each part's writer and a second handle on its file to read its size so far.
    parts: Vec<(ZipWriter<BufWriter<File>>, File)>,
    /// Size of the last entry of the open part: it is compressed and written out only when the next
    /// entry starts, so the file does not show it yet.
    open: u64,
    pub entries: Vec<Entry>,
}

impl PartsWriter {
    pub fn new(dir: &Path, limit: u64, password: Zeroizing<String>) -> Self {
        Self { dir: dir.to_path_buf(), limit, password, parts: Vec::new(), open: 0, entries: Vec::new() }
    }

    pub fn part_count(&self) -> u32 {
        self.parts.len() as u32
    }

    pub fn add(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        let full = match self.parts.last() {
            None => true,
            Some((_, probe)) => probe.metadata()?.len() + self.open + data.len() as u64 > self.limit,
        };
        if full {
            self.add_part()?;
        }
        self.open = data.len() as u64;
        let part = self.parts.len() as u32;
        let (zip, _) = self.parts.last_mut().expect("a part is open");
        zip.start_file(name, options(&self.password))?;
        zip.write_all(data)?;
        self.entries.push(Entry { name: name.into(), part, size: data.len() as u64, sha256: sha256_hex(data) });
        Ok(())
    }

    /// Writes `manifest` (already signed) into every part, closes them and returns their paths in order.
    pub fn finish(mut self, manifest: &[u8]) -> io::Result<Vec<PathBuf>> {
        if self.parts.is_empty() {
            self.add_part()?;
        }
        let password = std::mem::take(&mut self.password);
        let mut paths = Vec::new();
        for (i, (mut zip, _)) in self.parts.into_iter().enumerate() {
            zip.start_file(MANIFEST, options(&password))?;
            zip.write_all(manifest)?;
            zip.finish()?.flush()?;
            paths.push(self.dir.join(format!("part-{}.zip", i + 1)));
        }
        Ok(paths)
    }

    fn add_part(&mut self) -> io::Result<()> {
        let file = File::create(self.dir.join(format!("part-{}.zip", self.parts.len() + 1)))?;
        let probe = file.try_clone()?;
        self.parts.push((ZipWriter::new(BufWriter::new(file)), probe));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// Uploaded parts, checked completely: every part present (in any order, duplicates ignored), the
/// password right, the manifest's HMAC valid and every entry's size and SHA-256 as listed.
pub struct PartsReader {
    archives: HashMap<u32, ZipArchive<File>>,
    password: Zeroizing<String>,
    sizes: HashMap<String, (u32, u64, String)>,
    pub manifest: Manifest,
}

fn manifest_of(zip: &mut ZipArchive<File>, password: &str) -> Result<Manifest, Refusal> {
    let mut bytes = Vec::new();
    match zip.by_name_decrypt(MANIFEST, password.as_bytes()) {
        Ok(f) => {
            // The password passed AE-2's 2-byte check: a failure now is the entry's authentication code.
            f.take(MANIFEST_MAX).read_to_end(&mut bytes).map_err(|_| refuse("manifest_altered", ""))?;
        }
        Err(zip::result::ZipError::InvalidPassword) => return Err(refuse("wrong_password", "")),
        Err(_) => return Err(refuse("not_a_backup", "")),
    }
    open_signed(&bytes, password)
}

impl PartsReader {
    pub fn open(paths: &[PathBuf], password: &str) -> Result<Self, Refusal> {
        let mut manifest: Option<Manifest> = None;
        let mut archives = HashMap::new();
        for path in paths {
            let file = File::open(path).map_err(|_| refuse("not_a_backup", ""))?;
            let mut zip = ZipArchive::new(file).map_err(|_| refuse("not_a_backup", ""))?;
            let m = manifest_of(&mut zip, password)?;
            match &manifest {
                None => manifest = Some(m),
                Some(first) if *first != m => return Err(refuse("mixed_backups", "")),
                Some(_) => {}
            }
            let m = manifest.as_ref().expect("set above");
            let names: BTreeSet<String> = zip.file_names().filter_map(Result::ok).map(|n| n.into_owned()).collect();
            let part = (1..=m.parts).find(|p| {
                let listed: BTreeSet<String> =
                    m.entries.iter().filter(|e| e.part == *p).map(|e| e.name.clone()).collect();
                names.len() == listed.len() + 1 && names.contains(MANIFEST) && listed.iter().all(|n| names.contains(n))
            });
            let part = part.ok_or_else(|| refuse("unknown_part", ""))?;
            archives.entry(part).or_insert(zip);
        }
        let manifest = manifest.ok_or_else(|| refuse("missing_part", "1"))?;
        let missing: Vec<String> =
            (1..=manifest.parts).filter(|p| !archives.contains_key(p)).map(|p| p.to_string()).collect();
        if !missing.is_empty() {
            return Err(refuse("missing_part", missing.join(", ")));
        }
        let sizes = manifest.entries.iter().map(|e| (e.name.clone(), (e.part, e.size, e.sha256.clone()))).collect();
        let mut reader = Self { archives, password: Zeroizing::new(password.to_string()), sizes, manifest };
        let names: Vec<String> = reader.manifest.entries.iter().map(|e| e.name.clone()).collect();
        for name in names {
            reader.read(&name)?;
        }
        Ok(reader)
    }

    /// One entry's bytes, checked against the manifest.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>, Refusal> {
        let (part, size, sha) = self.sizes.get(name).cloned().ok_or_else(|| refuse("entry_altered", name))?;
        let zip = self.archives.get_mut(&part).ok_or_else(|| refuse("missing_part", part.to_string()))?;
        let mut bytes = Vec::with_capacity(size.min(64 << 20) as usize);
        let file = zip.by_name_decrypt(name, self.password.as_bytes()).map_err(|_| refuse("entry_altered", name))?;
        file.take(size + 1).read_to_end(&mut bytes).map_err(|_| refuse("entry_altered", name))?;
        if bytes.len() as u64 != size || sha256_hex(&bytes) != sha {
            return Err(refuse("entry_altered", name));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };

    fn manifest(entries: Vec<Entry>, parts: u32) -> Manifest {
        Manifest {
            format: FORMAT.into(),
            version: VERSION,
            export_id: Uuid::nil(),
            exported_at: "2026-12-12T00:00:00Z".into(),
            generator: "test".into(),
            schema: 73,
            company_id: Uuid::nil(),
            company_name: "Falcon".into(),
            parts,
            tables: BTreeMap::new(),
            files: 0,
            entries,
            excluded: vec![],
            kdf: new_kdf(KDF),
        }
    }

    fn write(dir: &Path, limit: u64, items: &[(&str, Vec<u8>)], pw: &str) -> (Vec<PathBuf>, Manifest) {
        let mut w = PartsWriter::new(dir, limit, Zeroizing::new(pw.into()));
        for (name, data) in items {
            w.add(name, data).unwrap();
        }
        let m = manifest(w.entries.clone(), w.part_count());
        let signed = sign(&m, pw).unwrap();
        (w.finish(&signed).unwrap(), m)
    }

    /// Incompressible bytes (xorshift).
    fn noise(n: usize) -> Vec<u8> {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    #[test]
    fn parts_split_verify_and_refuse() {
        let dir = std::env::temp_dir().join(format!("fiscenvo-archive-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pw = "a long backup passphrase";
        // Incompressible files of 40 KiB with a 64 KiB limit: one file per part, never split.
        let items: Vec<(&str, Vec<u8>)> = vec![
            ("data/a/000001.jsonl", b"{\"id\":1}\n".to_vec()),
            ("files/x", noise(40_000)),
            ("files/y", noise(40_000)),
        ];
        let (paths, m) = write(&dir, 64 * 1024, &items, pw);
        assert_eq!(paths.len(), 2, "{:?}", m.entries);
        assert_eq!(m.entries.iter().map(|e| e.part).collect::<Vec<_>>(), [1, 1, 2]);

        // Any order; a duplicate upload is ignored.
        let reversed: Vec<PathBuf> = vec![paths[1].clone(), paths[0].clone(), paths[1].clone()];
        let mut r = PartsReader::open(&reversed, pw).unwrap();
        assert_eq!(r.manifest, m);
        assert_eq!(r.read("files/y").unwrap(), noise(40_000));

        assert_eq!(PartsReader::open(&paths, "another long passphrase").err().unwrap().code, "wrong_password");
        assert_eq!(PartsReader::open(&paths[..1], pw).err().unwrap(), refuse("missing_part", "2"));

        // A part rewritten with the password but a changed file: its SHA-256 no longer matches.
        let signed = sign(&m, pw).unwrap();
        let mut w = PartsWriter::new(&dir.join("x"), 1 << 20, Zeroizing::new(pw.into()));
        std::fs::create_dir_all(dir.join("x")).unwrap();
        w.add("files/y", &noise(39_999)).unwrap();
        let forged = w.finish(&signed).unwrap();
        assert_eq!(
            PartsReader::open(&[paths[0].clone(), forged[0].clone()], pw).err().unwrap(),
            refuse("entry_altered", "files/y")
        );

        // A manifest edited without the HMAC key.
        let mut edited = m.clone();
        edited.tables.insert("invoices".into(), 99);
        let body = serde_json::to_string(&edited).unwrap();
        let original = String::from_utf8(signed).unwrap();
        let hmac = original.rsplit("\"hmac\":\"").next().unwrap().trim_end_matches("\"}");
        let tampered = format!("{{\"manifest\":{body},\"hmac\":\"{hmac}\"}}");
        assert_eq!(open_signed(tampered.as_bytes(), pw).err().unwrap().code, "manifest_altered");
        assert_eq!(open_signed(original.as_bytes(), pw).unwrap(), m);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
