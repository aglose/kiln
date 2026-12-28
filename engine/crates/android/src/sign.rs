//! Signing with the APK Signature Scheme v2, which every Android from 7.0 (API 24) checks, and the keystores for it.
//! v2 signs the bytes of the file, not the entries, so it costs one pass over the APK in pieces of 1 MB.

use crate::error::{At, Error, Result};
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use rsa::signature::{SignatureEncoding, Signer as _};
use sha2::{Digest, Sha256, Sha512};
use std::path::{Path, PathBuf};

pub(crate) const CHUNK: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Alg {
    Sha256,
    Sha512,
}

impl Alg {
    pub fn name(self) -> &'static str {
        match self {
            Alg::Sha256 => "sha256",
            Alg::Sha512 => "sha512",
        }
    }
    fn id(self) -> u32 {
        match self {
            Alg::Sha256 => 0x0103, // RSASSA-PKCS1-v1_5 with SHA2-256
            Alg::Sha512 => 0x0104,
        }
    }
    /// The digest of one piece of the file, or of the list of digests.
    fn prefixed(self, tag: u8, n: u32, data: &[u8]) -> Vec<u8> {
        let head = [&[tag][..], &n.to_le_bytes()].concat();
        match self {
            Alg::Sha256 => Sha256::new().chain_update(head).chain_update(data).finalize().to_vec(),
            Alg::Sha512 => Sha512::new().chain_update(head).chain_update(data).finalize().to_vec(),
        }
    }
    pub fn chunk(self, data: &[u8]) -> Vec<u8> {
        self.prefixed(0xa5, data.len() as u32, data)
    }
    pub fn chunks(self, data: &[u8]) -> Vec<Vec<u8>> {
        data.chunks(CHUNK as usize).map(|c| self.chunk(c)).collect()
    }
    pub fn top(self, chunks: &[Vec<u8>]) -> Vec<u8> {
        self.prefixed(0x5a, chunks.len() as u32, &chunks.concat())
    }
}

/// A private key with its certificates, ready to sign.
pub struct Signer {
    key: rsa::PrivateKey,
    /// The signing certificate first.
    certificates: Vec<Vec<u8>>,
    public_key: Vec<u8>,
    pub(crate) alg: Alg,
}

impl Signer {
    /// Opens a PKCS12 or JKS keystore. The alias is not case sensitive, as in Java.
    pub fn load(path: &Path, store_password: &str, alias: &str, key_password: &str) -> Result<Signer> {
        let data = std::fs::read(path).at(path)?;
        let (key, certificates) = if data.starts_with(&[0xfe, 0xed, 0xfe, 0xed]) {
            jks(&data, store_password, alias, key_password).map_err(|e| Error::at(path, e))?
        } else if data.starts_with(&[0xce, 0xce, 0xce, 0xce]) {
            return Err(Error::at(path, "JCEKS keystores are not supported; convert it with keytool -importkeystore -deststoretype pkcs12"));
        } else {
            pkcs12(&data, store_password, alias).map_err(|e| Error::at(path, e))?
        };
        Signer::new(&key, certificates).map_err(|e| Error::at(path, format!("the key {alias}: {e}")))
    }

    fn new(pkcs8: &[u8], certificates: Vec<Vec<u8>>) -> std::result::Result<Signer, String> {
        let key = rsa::PrivateKey::from_pkcs8_der(pkcs8).map_err(|e| format!("only RSA keys are supported, and this one cannot be read as one ({e})"))?;
        let public_key = key.to_public_key().to_public_key_der().map_err(|e| e.to_string())?.into_vec();
        let first = certificates.first().ok_or("there is no certificate for it")?;
        if !first.windows(public_key.len()).any(|w| w == public_key) {
            return Err("its certificate belongs to another key".into());
        }
        // The same choice as Android's signer: SHA-256 is as strong as RSA keys up to 3072 bits.
        let bits = rsa::traits::PublicKeyParts::n(&key).bit_width();
        let alg = if bits <= 3072 { Alg::Sha256 } else { Alg::Sha512 };
        Ok(Signer { key, certificates, public_key, alg })
    }

    /// The SHA-256 fingerprint of the certificate, by which Google's services know an app.
    pub fn fingerprint(&self) -> String {
        Sha256::digest(&self.certificates[0]).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
    }

    pub fn pkcs7(&self, data: &[u8]) -> Result<Vec<u8>> {
        let signature = rsa::pkcs1v15::SigningKey::<Sha256>::new(self.key.clone()).try_sign(data).map_err(|e| Error::new(format!("cannot sign: {e}")))?.to_vec();
        pkcs7(&signature, &self.certificates.concat())
    }

    /// The APK signing block for the digest over the whole file.
    pub(crate) fn block(&self, digest: &[u8]) -> Result<Vec<u8>> {
        let lp = |parts: &[&[u8]]| {
            let len: usize = parts.iter().map(|p| p.len()).sum();
            let mut v = (len as u32).to_le_bytes().to_vec();
            parts.iter().for_each(|p| v.extend(*p));
            v
        };
        let id = self.alg.id().to_le_bytes();
        let digests = lp(&[&lp(&[&id, &lp(&[digest])])]);
        let certificates: Vec<u8> = self.certificates.iter().flat_map(|c| lp(&[c])).collect();
        let signed = [digests, lp(&[&certificates]), lp(&[])].concat(); // no additional attributes
        let signature = match self.alg {
            Alg::Sha256 => rsa::pkcs1v15::SigningKey::<Sha256>::new(self.key.clone()).try_sign(&signed).map(|s| s.to_vec()),
            Alg::Sha512 => rsa::pkcs1v15::SigningKey::<Sha512>::new(self.key.clone()).try_sign(&signed).map(|s| s.to_vec()),
        }
        .map_err(|e| Error::new(format!("cannot sign the APK: {e}")))?;
        let signer = lp(&[&lp(&[&signed]), &lp(&[&lp(&[&id, &lp(&[&signature])])]), &lp(&[&self.public_key])]);
        let value = lp(&[&signer]);
        let mut pair = (value.len() as u64 + 4).to_le_bytes().to_vec();
        pair.extend(0x7109_871au32.to_le_bytes());
        pair.extend(value);
        let size = (pair.len() as u64 + 24).to_le_bytes();
        Ok([&size, &pair[..], &size, b"APK Sig Block 42"].concat())
    }
}

/// Detached PKCS #7 for a SHA256withRSA signature and its DER certificate chain, leaf first.
pub fn pkcs7(signature: &[u8], certificates: &[u8]) -> Result<Vec<u8>> {
    let (serial, issuer) = issuer(certificates).ok_or_else(|| Error::new("cannot read the certificate of the key"))?;
    let oid = |o: &[u8]| der(6, &[o]);
    let null = der(5, &[]);
    let sha256 = der(0x30, &[&oid(&[0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, 1]), &null]);
    let rsa = der(0x30, &[&oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 1]), &null]);
    let plain = der(0x30, &[&oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 7, 1])]);
    let one = der(2, &[&[1]]);
    let by = der(0x30, &[&one, &der(0x30, &[&issuer, &serial]), &sha256, &rsa, &der(4, &[signature])]);
    let signed = der(0x30, &[&one, &der(0x31, &[&sha256]), &plain, &der(0xa0, &[certificates]), &der(0x31, &[&by])]);
    Ok(der(0x30, &[&oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 7, 2]), &der(0xa0, &[&signed])]))
}

/// The serial number and the issuer of a certificate, by which a signature names it.
fn issuer(certificate: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let body = der_read(der_read(certificate, 0x30)?.0, 0x30)?.0;
    let rest = der_read(body, 0xa0).map_or(body, |version| version.1);
    let (serial, rest) = der_read(rest, 2)?;
    let (_, rest) = der_read(rest, 0x30)?;
    Some((der(2, &[serial]), der(0x30, &[der_read(rest, 0x30)?.0])))
}

type Found = (Vec<u8>, Vec<Vec<u8>>);

fn no_alias(alias: &str, known: &[String]) -> String {
    format!("there is no key with the alias {alias}; the keystore has {}", if known.is_empty() { "none".into() } else { known.join(", ") })
}

fn pkcs12(data: &[u8], password: &str, alias: &str) -> std::result::Result<Found, String> {
    use p12_keystore::{KeyStore, KeyStoreEntry, Pkcs12ImportPolicy};
    let store = KeyStore::from_pkcs12(data, password, Pkcs12ImportPolicy::Relaxed)
        .map_err(|e| format!("cannot open the keystore; the password may be wrong, or it is neither PKCS12 nor JKS ({e})"))?;
    let keys = || store.entries().filter_map(|(n, e)| if let KeyStoreEntry::PrivateKeyChain(k) = e { Some((n, k)) } else { None });
    let (_, k) = keys().find(|(n, _)| n.to_lowercase() == alias.to_lowercase()).ok_or_else(|| no_alias(alias, &keys().map(|k| k.0.clone()).collect::<Vec<_>>()))?;
    Ok((k.key().as_der().to_vec(), k.certs().iter().map(|c| c.as_der().to_vec()).collect()))
}

/// Java's own older format. Its checks and its key protection are SHA-1 over the password in UTF-16.
fn jks(data: &[u8], store_password: &str, alias: &str, key_password: &str) -> std::result::Result<Found, String> {
    use sha1::Sha1;
    let wide = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    let split = data.len().checked_sub(20).ok_or("the keystore is damaged")?;
    let (body, sum) = data.split_at(split);
    let own = Sha1::new().chain_update(wide(store_password)).chain_update(b"Mighty Aphrodite").chain_update(body).finalize();
    if own[..] != *sum {
        return Err("the password of the keystore is wrong, or the file is damaged".into());
    }
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> std::result::Result<&'a [u8], String> {
            let (a, b) = self.0.split_at_checked(n).ok_or("the keystore is damaged")?;
            self.0 = b;
            Ok(a)
        }
        fn u32(&mut self) -> std::result::Result<usize, String> {
            Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()) as usize)
        }
        fn text(&mut self) -> std::result::Result<String, String> {
            let n = u16::from_be_bytes(self.take(2)?.try_into().unwrap()) as usize;
            Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
        }
        fn bytes(&mut self) -> std::result::Result<&'a [u8], String> {
            let n = self.u32()?;
            self.take(n)
        }
    }
    let mut r = Reader(&body[4..]);
    let version = r.u32()?;
    let count = r.u32()?;
    let mut known = Vec::new();
    for _ in 0..count {
        let is_key = r.u32()? == 1;
        let name = r.text()?;
        r.take(8)?; // creation time
        let protected = if is_key { r.bytes()? } else { &[] };
        let mut chain = Vec::new();
        for _ in 0..if is_key { r.u32()? } else { 1 } {
            if version == 2 {
                r.text()?; // the kind of certificate: X.509
            }
            chain.push(r.bytes()?.to_vec());
        }
        if !is_key || name.to_lowercase() != alias.to_lowercase() {
            known.extend(is_key.then_some(name));
            continue;
        }
        // EncryptedPrivateKeyInfo: the algorithm, then the salt, the data and a checksum in one string.
        let inner = der_read(protected, 0x30).and_then(|(s, _)| der_read(s, 0x30)).and_then(|(_, rest)| der_read(rest, 0x04));
        let secret = inner.ok_or("the protection of the key is not known")?.0;
        let n = secret.len().checked_sub(40).ok_or("the key is damaged")?;
        let (salt, password) = (&secret[..20], wide(key_password));
        let (mut pad, mut key) = (salt.to_vec(), Vec::with_capacity(n));
        for block in secret[20..20 + n].chunks(20) {
            pad = Sha1::new().chain_update(&password).chain_update(&pad).finalize().to_vec();
            key.extend(block.iter().zip(&pad).map(|(a, b)| a ^ b));
        }
        if Sha1::new().chain_update(&password).chain_update(&key).finalize()[..] != secret[20 + n..] {
            return Err(format!("the password of the key {alias} is wrong"));
        }
        return Ok((key, chain));
    }
    Err(no_alias(alias, &known))
}

/// Reads one DER value with this tag: (content, what follows).
fn der_read(b: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&t, &l) = (b.first()?, b.get(1)?);
    let (len, head) = if l < 0x80 {
        (l as usize, 2)
    } else {
        let n = (l & 0x7f) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        (b.get(2..2 + n)?.iter().fold(0, |v, x| v << 8 | *x as usize), 2 + n)
    };
    (t == tag).then_some(())?;
    b.get(head..)?.split_at_checked(len)
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let content = parts.concat();
    let mut out = vec![tag];
    if content.len() < 0x80 {
        out.push(content.len() as u8);
    } else {
        let bytes = (content.len() as u32).to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (4 - skip) as u8);
        out.extend(&bytes[skip..]);
    }
    out.extend(content);
    out
}

pub const DEBUG_PASSWORD: &str = "android";
pub const DEBUG_ALIAS: &str = "androiddebugkey";

fn contains_regular_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_file() || (ft.is_dir() && contains_regular_files(&entry.path())) {
            return true;
        }
    }
    false
}

fn clean_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => { out.pop(); }
            other => out.push(other),
        }
    }
    out
}

fn default_debug_keystore_with(env: impl Fn(&str) -> Option<PathBuf>) -> Result<PathBuf> {
    if let Some(dir) = env("ANDROID_USER_HOME") {
        return Ok(dir.join("debug.keystore"));
    }
    if let Some(root) = env("ANDROID_PREFS_ROOT").or_else(|| env("ANDROID_SDK_HOME")).or_else(|| env("TEST_TMPDIR")) {
        return Ok(root.join(".android/debug.keystore"));
    }
    if let Some(xdg) = env("XDG_CONFIG_HOME") {
        let dir = xdg.join(".android");
        if contains_regular_files(&dir.join("avd")) || dir.join("debug.keystore").is_file() {
            return Ok(dir.join("debug.keystore"));
        }
    }
    let home = env("HOME").ok_or_else(|| Error::new("cannot find the home folder for the debug keystore: HOME is not set"))?;
    Ok(home.join(".android/debug.keystore"))
}

fn default_debug_keystores_with(env: impl Fn(&str) -> Option<PathBuf>, user_home: Option<&Path>) -> Vec<PathBuf> {
    if let Some(dir) = env("ANDROID_USER_HOME") {
        return vec![dir.join("debug.keystore")];
    }
    if let Some(root) = env("ANDROID_PREFS_ROOT").or_else(|| env("ANDROID_SDK_HOME")).or_else(|| env("TEST_TMPDIR")) {
        return vec![root.join(".android/debug.keystore")];
    }
    let mut out = vec![];
    if let Some(xdg) = env("XDG_CONFIG_HOME") {
        out.push(xdg.join(".android/debug.keystore"));
    }
    // AGP consults Java's `user.home` before `$HOME`. On Linux `user.home` comes from the
    // password database, so it can differ from `$HOME` when a script changes the latter.
    if let Some(home) = user_home.filter(|h| h.is_absolute()) {
        out.push(home.join(".android/debug.keystore"));
    }
    if let Some(home) = env("HOME") {
        out.push(home.join(".config/.android/debug.keystore"));
        out.push(home.join(".android/debug.keystore"));
    }
    out
}

/// Where Android's tools keep the debug keystore of this user. Using the same one lets an app that Gradle installed
/// be updated by Tandoor and the other way round.
pub fn default_debug_keystore() -> Result<PathBuf> {
    default_debug_keystore_with(|n| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from))
}

/// Whether `path` is one of Android's standard user-level default debug keystore locations
/// (including AGP's XDG fallback `$XDG_CONFIG_HOME/.android/debug.keystore`, `$HOME/.config/.android/debug.keystore`,
/// and `<user_home>/.android/debug.keystore` for the Java `user.home` that Gradle reported).
/// Never matches a project-local keystore.
pub fn is_default_debug_keystore(path: &Path, user_home: Option<&Path>) -> bool {
    is_default_debug_keystore_with(path, |n| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from), user_home)
}

fn is_default_debug_keystore_with(path: &Path, env: impl Fn(&str) -> Option<PathBuf>, user_home: Option<&Path>) -> bool {
    let target = clean_path(path);
    default_debug_keystores_with(env, user_home).into_iter().any(|c| clean_path(&c) == target)
}

/// Opens the debug keystore and creates it when it is missing, like Android's build: password `android`,
/// alias `androiddebugkey`, a new RSA key of 2048 bits that is valid for 30 years.
pub fn debug_signer(path: &Path) -> Result<Signer> {
    if !path.exists() {
        create_debug_keystore(path)?;
    }
    Signer::load(path, DEBUG_PASSWORD, DEBUG_ALIAS, DEBUG_PASSWORD)
}

fn create_debug_keystore(path: &Path) -> Result<()> {
    use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKey, PrivateKeyChain};
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let fail = |e: String| Error::at(path, format!("cannot create the debug keystore: {e}"));
    let key = rsa::PrivateKey::new(&mut p12_keystore::rand::rng(), 2048).map_err(|e| fail(e.to_string()))?;
    let pkcs8 = key.to_pkcs8_der().map_err(|e| fail(e.to_string()))?;
    let public = key.to_public_key().to_public_key_der().map_err(|e| fail(e.to_string()))?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| fail(e.to_string()))?.as_secs();
    let certificate = certificate(&key, public.as_bytes(), now).map_err(fail)?;
    let mut store = KeyStore::new();
    let chain = PrivateKeyChain::new(
        &Sha256::digest(&certificate)[..20],
        PrivateKey::from_der(pkcs8.as_bytes()).map_err(|e| fail(e.to_string()))?,
        [Certificate::from_der(&certificate).map_err(|e| fail(e.to_string()))?],
    );
    store.add_entry(DEBUG_ALIAS, KeyStoreEntry::PrivateKeyChain(chain));
    let data = store.writer(DEBUG_PASSWORD).write().map_err(|e| fail(e.to_string()))?;

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).at(dir)?;
    }
    let temp = crate::temp_beside(path);
    let written = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp).and_then(|mut f| f.write_all(&data).and(f.sync_all()));
    // A link instead of a rename: if another program made the keystore meanwhile, that one stays.
    let linked = written.and_then(|()| std::fs::hard_link(&temp, path));
    let _ = std::fs::remove_file(&temp);
    match linked {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(fail(e.to_string())),
        _ => Ok(()),
    }
}

/// A self-signed certificate as Android's tools make it: X.509 version 1, serial number 1,
/// C=US, O=Android, CN=Android Debug.
fn certificate(key: &rsa::PrivateKey, public: &[u8], now: u64) -> std::result::Result<Vec<u8>, String> {
    let sha256_rsa = der(0x30, &[&der(0x06, &[&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]]), &[0x05, 0x00]]);
    let part = |id: u8, text: &str| der(0x31, &[&der(0x30, &[&der(0x06, &[&[0x55, 0x04, id]]), &der(0x13, &[text.as_bytes()])])]);
    let name = der(0x30, &[&part(6, "US"), &part(10, "Android"), &part(3, "Android Debug")]);
    let validity = der(0x30, &[&time(now), &time(now + 30 * 365 * 86400)]);
    let body = der(0x30, &[&der(0x02, &[&[1]]), &sha256_rsa, &name, &validity, &name, public]);
    let signature = rsa::pkcs1v15::SigningKey::<Sha256>::new(key.clone()).try_sign(&body).map_err(|e| e.to_string())?.to_vec();
    Ok(der(0x30, &[&body, &sha256_rsa, &der(0x03, &[&[0], &signature])]))
}

/// Seconds since 1970 as a DER time: two digits for the year before 2050, four from then on.
fn time(t: u64) -> Vec<u8> {
    let (days, s) = ((t / 86400) as i64, t % 86400);
    // Days to date with years that start in March, so that the leap day is the last one.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + (m <= 2) as i64;
    let rest = format!("{m:02}{d:02}{:02}{:02}{:02}Z", s / 3600, s / 60 % 60, s % 60);
    if y < 2050 { der(0x17, &[format!("{:02}{rest}", y % 100).as_bytes()]) } else { der(0x18, &[format!("{y}{rest}").as_bytes()]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(time(951_782_400), der(0x17, &[b"000229000000Z"]));
        assert_eq!(time(4_102_444_799), der(0x18, &[b"20991231235959Z"]));
        assert_eq!(time(2_524_607_999), der(0x17, &[b"491231235959Z"]));
    }

    #[test]
    fn der_round_trip() {
        let long = der(4, &[&[7; 300]]);
        assert_eq!(der_read(&long, 4), Some((&[7; 300][..], &[][..])));
        assert!(der_read(&long[..200], 4).is_none() && der_read(&long, 5).is_none() && der_read(&[4, 0x80], 4).is_none());
    }

    #[test]
    fn default_debug_keystore_follows_agp_xdg_and_rejects_project_local_stores() {
        let root = std::env::temp_dir().join(format!("tandoor-sign-xdg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home/runner");
        let xdg = home.join(".config");
        let custom_xdg = root.join("xdg");
        let env_map = |pairs: &[(&str, PathBuf)]| {
            let pairs: Vec<(String, PathBuf)> = pairs.iter().map(|(k, v)| ((*k).into(), v.clone())).collect();
            move |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
        };

        // Without XDG avd/keystore files, default_debug_keystore uses $HOME/.android/debug.keystore,
        // while is_default_debug_keystore recognizes both $HOME/.android and $HOME/.config/.android.
        let basic = env_map(&[("HOME", home.clone()), ("XDG_CONFIG_HOME", xdg.clone())]);
        assert_eq!(default_debug_keystore_with(&basic).unwrap(), home.join(".android/debug.keystore"));
        assert!(is_default_debug_keystore_with(&home.join(".android/debug.keystore"), &basic, None));
        assert!(is_default_debug_keystore_with(&home.join(".config/.android/debug.keystore"), &basic, None));
        assert!(!is_default_debug_keystore_with(&root.join("project/team/.android/debug.keystore"), &basic, None));
        assert!(!is_default_debug_keystore_with(&root.join("project/app/debug.keystore"), &basic, None));

        // A script may point HOME at an empty folder while Java's user.home (from the password
        // database) stays the real home. Gradle then signs with <user.home>/.android/debug.keystore.
        let empty = root.join("tmp/empty");
        let moved = env_map(&[("HOME", empty.clone()), ("XDG_CONFIG_HOME", xdg.clone())]);
        let real = home.join(".android/debug.keystore");
        assert!(!is_default_debug_keystore_with(&real, &moved, None));
        assert!(is_default_debug_keystore_with(&real, &moved, Some(&home)));
        assert!(!is_default_debug_keystore_with(&root.join("project/app/debug.keystore"), &moved, Some(&home)));
        assert!(!is_default_debug_keystore_with(&home.join("project/.android/debug.keystore"), &moved, Some(&home)));
        assert!(!is_default_debug_keystore_with(&real, &moved, Some(Path::new("relative/home"))));

        // When $XDG_CONFIG_HOME/.android/avd contains a regular file (as on GitHub Actions Ubuntu runners),
        // default_debug_keystore matches AGP's AbstractAndroidLocations and selects $XDG_CONFIG_HOME/.android/debug.keystore.
        let avd = xdg.join(".android/avd");
        std::fs::create_dir_all(&avd).unwrap();
        std::fs::write(avd.join("pixel.ini"), b"path=pixel.avd\n").unwrap();
        assert_eq!(default_debug_keystore_with(&basic).unwrap(), xdg.join(".android/debug.keystore"));

        // Custom XDG_CONFIG_HOME outside $HOME is also recognized.
        let custom = env_map(&[("HOME", home.clone()), ("XDG_CONFIG_HOME", custom_xdg.clone())]);
        assert!(is_default_debug_keystore_with(&custom_xdg.join(".android/debug.keystore"), &custom, None));
        let ks = custom_xdg.join(".android/debug.keystore");
        std::fs::create_dir_all(ks.parent().unwrap()).unwrap();
        std::fs::write(&ks, b"").unwrap();
        assert_eq!(default_debug_keystore_with(&custom).unwrap(), ks);

        // Explicit ANDROID_USER_HOME overrides both HOME and XDG_CONFIG_HOME.
        let override_dir = root.join("explicit-android");
        let explicit = env_map(&[("HOME", home.clone()), ("XDG_CONFIG_HOME", xdg.clone()), ("ANDROID_USER_HOME", override_dir.clone())]);
        assert_eq!(default_debug_keystore_with(&explicit).unwrap(), override_dir.join("debug.keystore"));
        assert!(is_default_debug_keystore_with(&override_dir.join("debug.keystore"), &explicit, Some(&home)));
        assert!(!is_default_debug_keystore_with(&home.join(".config/.android/debug.keystore"), &explicit, None));
        // An explicit override also wins over the reported user.home, as in AGP.
        assert!(!is_default_debug_keystore_with(&home.join(".android/debug.keystore"), &explicit, Some(&home)));

        let _ = std::fs::remove_dir_all(&root);
    }
}
