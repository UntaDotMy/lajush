//! Where a release was built, read from the attestation published with it: an update needs no GitHub CLI and no sign-in for that (see `docs/releases.md`).
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::Value;

/// The attestation's name in a release.
pub const ASSET: &str = "lajush.sigstore.json";
/// The authority that signs the certificate of every attestation GitHub makes for a public repository, valid until October 2031. From `trusted_root.json` of the `sigstore` 4.6.0 package.
const AUTHORITY: &str = include_str!("sigstore-intermediate.crt");
/// The workflow a release comes from, as its certificate names it: this repository's release workflow on the protected branch, not one changed on another branch.
const BUILDER: &str = "https://github.com/UntaDotMy/lajush/.github/workflows/release.yml@refs/heads/dev";
/// Who vouched to the authority that this workflow was running: GitHub Actions.
const ISSUER: &str = "https://token.actions.githubusercontent.com";
/// The certificate's field with the names of its owner (2.5.29.17).
const NAMES_FIELD: &[u8] = &[0x55, 0x1d, 0x11];
/// The certificate's field with who vouched for its owner (1.3.6.1.4.1.57264.1.8).
const ISSUER_FIELD: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x08];

const SEQUENCE: u8 = 0x30;
const BITS: u8 = 0x03;
const OCTETS: u8 = 0x04;
const OBJECT: u8 = 0x06;
const TEXT: u8 = 0x0c;
const URI: u8 = 0x86;
/// The fields of a certificate before its key: version, serial number, algorithm, issuer, validity and subject.
const BEFORE_THE_KEY: [u8; 6] = [0xa0, 0x02, SEQUENCE, SEQUENCE, SEQUENCE, SEQUENCE];
const EXTENSIONS: u8 = 0xa3;

/// One value of a certificate: what stands in it, and all its bytes.
struct Field<'a> {
    content: &'a [u8],
    whole: &'a [u8],
}

/// Takes the next value off `der`, which must be of the kind `tag`. @param der: what is left to read. @param tag: the kind.
fn take<'a>(der: &mut &'a [u8], tag: u8) -> Option<Field<'a>> {
    let all = *der;
    let [kind, first, rest @ ..] = all else { return None };
    let (len, rest) = if *first < 0x80 {
        (usize::from(*first), rest)
    } else {
        let (len, rest) = rest.split_at_checked(usize::from(first & 0x7f))?;
        if len.is_empty() || len.len() > 3 {
            return None;
        }
        (len.iter().fold(0, |len, byte| len << 8 | usize::from(*byte)), rest)
    };
    let (content, rest) = rest.split_at_checked(len)?;
    *der = rest;
    (*kind == tag).then_some(Field { content, whole: &all[..all.len() - rest.len()] })
}

/// Takes a string of whole bytes off `der`. @param der: what is left to read.
fn take_bits<'a>(der: &mut &'a [u8]) -> Option<&'a [u8]> {
    take(der, BITS)?.content.strip_prefix(&[0])
}

/// What is read of a certificate.
struct Certificate<'a> {
    signed: &'a [u8],
    signature: &'a [u8],
    key: &'a [u8],
    extensions: &'a [u8],
}

impl<'a> Certificate<'a> {
    /// @param der: the certificate.
    fn read(mut der: &'a [u8]) -> Option<Certificate<'a>> {
        let mut parts = take(&mut der, SEQUENCE)?.content;
        let signed = take(&mut parts, SEQUENCE)?;
        take(&mut parts, SEQUENCE)?;
        let signature = take_bits(&mut parts)?;
        let mut fields = signed.content;
        for tag in BEFORE_THE_KEY {
            take(&mut fields, tag)?;
        }
        let mut key = take(&mut fields, SEQUENCE)?.content;
        take(&mut key, SEQUENCE)?;
        let key = take_bits(&mut key)?;
        let extensions = take(&mut take(&mut fields, EXTENSIONS)?.content, SEQUENCE)?.content;
        Some(Certificate { signed: signed.whole, signature, key, extensions })
    }

    /// The content of the extension `name`. @param name: its object identifier.
    fn extension(&self, name: &[u8]) -> Option<&'a [u8]> {
        let mut left = self.extensions;
        while !left.is_empty() {
            let mut one = take(&mut left, SEQUENCE)?.content;
            if take(&mut one, OBJECT)?.content == name {
                const CRITICAL: u8 = 0x01;
                if one.first() == Some(&CRITICAL) {
                    take(&mut one, CRITICAL)?;
                }
                return Some(take(&mut one, OCTETS)?.content);
            }
        }
        None
    }

    /// The owner's only name, if that is an address.
    fn owner(&self) -> Option<&'a [u8]> {
        let mut names = take(&mut self.extension(NAMES_FIELD)?, SEQUENCE)?.content;
        let name = take(&mut names, URI)?.content;
        names.is_empty().then_some(name)
    }

    /// Who vouched for the owner.
    fn issuer(&self) -> Option<&'a [u8]> {
        Some(take(&mut self.extension(ISSUER_FIELD)?, TEXT)?.content)
    }
}

/// The bytes of a certificate in its text form. @param pem: the text.
fn from_pem(pem: &str) -> Option<Vec<u8>> {
    let text: String = pem.lines().filter(|line| !line.starts_with('-')).collect();
    BASE64_STANDARD.decode(text).ok()
}

/// The two kinds of key an attestation has: the workflow's own, and the authority's.
#[derive(Clone, Copy)]
enum Curve {
    P256,
    P384,
}

/// Whether `signature` is one that the holder of `key` made of `message`: ECDSA with SHA-256 for a P-256 key and with SHA-384 for a P-384 key.
/// @param curve: the key's kind. @param key: the public key, a point in its long form. @param message: what was signed. @param signature: the signature in DER.
#[cfg(unix)]
fn signed(curve: Curve, key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, ECDSA_P384_SHA384_ASN1, UnparsedPublicKey};
    aws_lc_rs::init();
    let algorithm = match curve {
        Curve::P256 => &ECDSA_P256_SHA256_ASN1,
        Curve::P384 => &ECDSA_P384_SHA384_ASN1,
    };
    UnparsedPublicKey::new(algorithm, key).verify(message, signature).is_ok()
}

/// Whether `signature` is one that the holder of `key` made of `message`: ECDSA with SHA-256 for a P-256 key and with SHA-384 for a P-384 key.
/// @param curve: the key's kind. @param key: the public key, a point in its long form. @param message: what was signed. @param signature: the signature in DER.
#[cfg(windows)]
fn signed(curve: Curve, key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use sha2::Digest as _;
    use windows_sys::Win32::Security::Cryptography as cng;
    let (algorithm, kind, magic, size, digest) = match curve {
        Curve::P256 => (
            cng::BCRYPT_ECDSA_P256_ALG_HANDLE,
            cng::BCRYPT_ECCPUBLIC_BLOB,
            cng::BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
            32_u8,
            sha2::Sha256::digest(message).to_vec(),
        ),
        Curve::P384 => (
            cng::BCRYPT_ECDSA_P384_ALG_HANDLE,
            cng::BCRYPT_ECCPUBLIC_BLOB,
            cng::BCRYPT_ECDSA_PUBLIC_P384_MAGIC,
            48_u8,
            sha2::Sha384::digest(message).to_vec(),
        ),
    };
    let half = usize::from(size);
    let (Some(point), Some(signature)) = (key.strip_prefix(&[4]).filter(|point| point.len() == 2 * half), two_numbers(signature, half))
    else {
        return false;
    };
    let mut blob = Vec::with_capacity(8 + point.len());
    blob.extend_from_slice(&magic.to_ne_bytes());
    blob.extend_from_slice(&u32::from(size).to_ne_bytes());
    blob.extend_from_slice(point);
    let mut handle = std::ptr::null_mut();
    // SAFETY: the algorithm is one of Windows' own handles, `blob` is a whole public key of `blob.len()` bytes, and `handle` is closed below.
    let imported =
        unsafe { cng::BCryptImportKeyPair(algorithm, std::ptr::null_mut(), kind, &mut handle, blob.as_ptr(), u32::from(2 * size + 8), 0) };
    if imported != 0 {
        return false;
    }
    // SAFETY: `handle` is the key imported above; the digest and the signature are given with their own lengths, and nothing is written.
    let status = unsafe {
        cng::BCryptVerifySignature(handle, std::ptr::null(), digest.as_ptr(), u32::from(size), signature.as_ptr(), u32::from(2 * size), 0)
    };
    // SAFETY: `handle` was opened above and is not used again.
    unsafe { cng::BCryptDestroyKey(handle) };
    status == 0
}

/// The two numbers of a signature in DER, one after the other in `half` bytes each, as Windows takes them. @param der: the signature. @param half: the bytes of one number.
#[cfg(windows)]
fn two_numbers(mut der: &[u8], half: usize) -> Option<Vec<u8>> {
    const NUMBER: u8 = 0x02;
    let mut numbers = take(&mut der, SEQUENCE)?.content;
    let mut out = Vec::with_capacity(2 * half);
    for _ in 0..2 {
        let number = take(&mut numbers, NUMBER)?.content;
        let number = number.strip_prefix(&[0]).unwrap_or(number);
        out.resize(out.len() + half.checked_sub(number.len())?, 0);
        out.extend_from_slice(number);
    }
    Some(out)
}

/// The files an attestation names, once everything about it holds: the authority signed its certificate, that certificate belongs to `builder`, and `builder` signed the list.
/// @param bundle: the attestation as published. @param authority: the authority's certificate. @param builder: the workflow it must come from.
fn attested(bundle: &[u8], authority: &str, builder: &str) -> Result<Vec<Value>, &'static str> {
    let bundle: Value = serde_json::from_slice(bundle).map_err(|_| "it cannot be read")?;
    // @param value: a text in base64.
    let bytes = |value: &Value| value.as_str().and_then(|text| BASE64_STANDARD.decode(text).ok()).ok_or("it is not complete");
    let certificate = bytes(&bundle["verificationMaterial"]["certificate"]["rawBytes"])?;
    let certificate = Certificate::read(&certificate).ok_or("its certificate cannot be read")?;
    let authority = from_pem(authority).ok_or("the authority's certificate cannot be read")?;
    let authority = Certificate::read(&authority).ok_or("the authority's certificate cannot be read")?;
    if !signed(Curve::P384, authority.key, certificate.signed, certificate.signature) {
        return Err("its certificate is not from the authority this program knows");
    }
    if certificate.issuer() != Some(ISSUER.as_bytes()) || certificate.owner() != Some(builder.as_bytes()) {
        return Err("it was not made by this repository's release workflow");
    }
    let envelope = &bundle["dsseEnvelope"];
    let list = bytes(&envelope["payload"])?;
    let kind = envelope["payloadType"].as_str().ok_or("it is not complete")?;
    let signature = bytes(&envelope["signatures"][0]["sig"])?;
    let mut message = format!("DSSEv1 {} {kind} {} ", kind.len(), list.len()).into_bytes();
    message.extend_from_slice(&list);
    if !signed(Curve::P256, certificate.key, &message, &signature) {
        return Err("its signature does not fit what it says");
    }
    let mut list: Value = serde_json::from_slice(&list).map_err(|_| "its list of files cannot be read")?;
    if kind != "application/vnd.in-toto+json" || list["predicateType"] != "https://slsa.dev/provenance/v1" {
        return Err("it does not say where the files were built");
    }
    match list["subject"].take() {
        Value::Array(files) => Ok(files),
        _ => Err("it names no files"),
    }
}

/// The name and the SHA-256 of one file of an attestation. @param file: its entry.
fn entry(file: &Value) -> Option<(&str, &str)> {
    Some((file["name"].as_str()?, file["digest"]["sha256"].as_str().filter(|sum| sum.len() == 64)?))
}

/// The SHA-256 this repository's release workflow gave the file `name`, by the attestation `bundle`. @param bundle: the attestation as published. @param name: the file's name in the release.
pub fn checksum_of(bundle: &[u8], name: &str) -> Result<String, String> {
    let files = attested(bundle, AUTHORITY, BUILDER)?;
    let sum = files.iter().filter_map(entry).find_map(|(file, sum)| (file == name).then_some(sum));
    Ok(sum.ok_or_else(|| format!("it does not name {name}"))?.to_owned())
}

/// `lajush verify ATTESTATION FILE...`: whether this repository's release workflow built each file. @param args: the arguments after the command's name.
pub fn main(args: &[&str]) -> u8 {
    let [bundle, files @ ..] = args else {
        eprintln!("usage: lajush verify {ASSET} FILE...");
        return 2;
    };
    if files.is_empty() || args.iter().any(|arg| arg.starts_with('-')) {
        eprintln!("usage: lajush verify {ASSET} FILE...");
        return 2;
    }
    let attested = std::fs::read(bundle)
        .map_err(|e| crate::builtin_io::os_error_text(&e))
        .and_then(|bytes| attested(&bytes, AUTHORITY, BUILDER).map_err(str::to_owned));
    let attested = match attested {
        Ok(attested) => attested,
        Err(why) => {
            eprintln!("lajush: {bundle}: {why}");
            return 1;
        }
    };
    let mut status = 0;
    for file in files {
        let sum = match crate::update::sha256_file(std::path::Path::new(file)) {
            Ok(sum) => sum,
            Err(e) => {
                eprintln!("lajush: {file}: {}", crate::builtin_io::os_error_text(&e));
                status = 1;
                continue;
            }
        };
        match attested.iter().filter_map(entry).find(|(_, attested)| *attested == sum) {
            Some((name, _)) => status = status.max(crate::cli::print_stdout_line("lajush", &format!("{file}: {name} of {BUILDER}"))),
            None => {
                eprintln!("lajush: {file}: not a file the release workflow built");
                status = 1;
            }
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The attestation published for codegraphV v0.0.16, made by the same action as this repository's.
    const REAL: &str = include_str!("../tests/data/codegraphV-v0.0.16.sigstore.json");
    const ITS_BUILDER: &str = "https://github.com/UntaDotMy/codegraphV/.github/workflows/rust-release.yml@refs/tags/v0.0.16";

    /// The real attestation with one part changed. @param change: changes it.
    fn changed(change: impl Fn(&mut Value)) -> Vec<u8> {
        let mut bundle: Value = serde_json::from_str(REAL).unwrap();
        change(&mut bundle);
        bundle.to_string().into_bytes()
    }

    /// A base64 text with one bit of a byte in it turned. @param text: the text. @param at: the byte, counted from the end.
    fn turned(text: &Value, at: usize) -> Value {
        let mut bytes = BASE64_STANDARD.decode(text.as_str().unwrap()).unwrap();
        let at = bytes.len() - at;
        bytes[at] ^= 1;
        Value::from(BASE64_STANDARD.encode(bytes))
    }

    #[test]
    fn a_real_attestation_gives_the_files_it_was_made_for() {
        let files = attested(REAL.as_bytes(), AUTHORITY, ITS_BUILDER).unwrap();
        let names: Vec<_> = files.iter().filter_map(entry).map(|(name, _)| name).collect();
        assert_eq!(
            names,
            [
                "SHA256SUMS",
                "codegraphV-v0.0.16-linux-x64.tar.gz",
                "codegraphV-v0.0.16-macos-x64.tar.gz",
                "codegraphV-v0.0.16-windows-x64.zip"
            ]
        );
        assert_eq!(entry(&files[0]).unwrap().1.len(), 64);
    }

    #[test]
    fn only_the_named_workflow_on_the_named_branch_counts() {
        let refused = Err("it was not made by this repository's release workflow");
        for builder in [
            BUILDER,
            "https://github.com/UntaDotMy/codegraphV/.github/workflows/rust-release.yml@refs/tags/v0.0.1",
            "https://github.com/UntaDotMy/codegraphV/.github/workflows/rust-release.yml",
            "https://github.com/UntaDotMy/codegraphV/.github/workflows/other.yml@refs/tags/v0.0.16",
        ] {
            assert_eq!(attested(REAL.as_bytes(), AUTHORITY, builder), refused, "{builder}");
        }
        assert_eq!(checksum_of(REAL.as_bytes(), "SHA256SUMS").unwrap_err(), "it was not made by this repository's release workflow");
    }

    #[test]
    fn a_changed_attestation_does_not_hold() {
        // @param bundle: the attestation. @param at: the byte to turn over.
        let certificate = |bundle: &mut Value, at| {
            let der = &mut bundle["verificationMaterial"]["certificate"]["rawBytes"];
            *der = turned(der, at);
        };
        let rows: [(&str, Vec<u8>, &str); 9] = [
            (
                "list",
                changed(|b| b["dsseEnvelope"]["payload"] = turned(&b["dsseEnvelope"]["payload"], 40)),
                "its signature does not fit what it says",
            ),
            ("kind", changed(|b| b["dsseEnvelope"]["payloadType"] = "text/plain".into()), "its signature does not fit what it says"),
            (
                "signature",
                changed(|b| b["dsseEnvelope"]["signatures"][0]["sig"] = turned(&b["dsseEnvelope"]["signatures"][0]["sig"], 1)),
                "its signature does not fit what it says",
            ),
            ("no signature", changed(|b| b["dsseEnvelope"]["signatures"] = Value::Array(Vec::new())), "it is not complete"),
            ("the authority's signature", changed(|b| certificate(b, 1)), "its certificate is not from the authority this program knows"),
            ("the certificate's fields", changed(|b| certificate(b, 300)), "its certificate is not from the authority this program knows"),
            ("no certificate", changed(|b| b["verificationMaterial"]["certificate"] = Value::Null), "it is not complete"),
            (
                "an empty certificate",
                changed(|b| b["verificationMaterial"]["certificate"]["rawBytes"] = "".into()),
                "its certificate cannot be read",
            ),
            ("not JSON", b"<html>".to_vec(), "it cannot be read"),
        ];
        for (what, bundle, why) in rows {
            assert_eq!(attested(&bundle, AUTHORITY, ITS_BUILDER), Err(why), "{what}");
        }
    }

    #[test]
    fn another_authority_s_word_does_not_count() {
        let own: Value = serde_json::from_str(REAL).unwrap();
        let own = own["verificationMaterial"]["certificate"]["rawBytes"].as_str().unwrap().to_owned();
        assert_eq!(attested(REAL.as_bytes(), &own, ITS_BUILDER), Err("its certificate is not from the authority this program knows"));
    }

    #[test]
    fn a_certificate_cut_anywhere_is_not_read() {
        let bundle: Value = serde_json::from_str(REAL).unwrap();
        let whole = BASE64_STANDARD.decode(bundle["verificationMaterial"]["certificate"]["rawBytes"].as_str().unwrap()).unwrap();
        assert!(Certificate::read(&whole).is_some());
        for len in 0..whole.len() {
            assert!(Certificate::read(&whole[..len]).is_none(), "{len}");
        }
    }
}
