//! The digests of files, and what each is called.

use std::io;

use sha2::digest::DynDigest;

use super::crc::Crc;
use super::md5::Md5;
use super::sha512::Sha512;
use super::sm3::Sm3;

/// The lengths of SHA-2 and SHA-3, in bits.
pub(super) const LENGTHS: [usize; 4] = [224, 256, 384, 512];

/// The longest BLAKE2b digest, in bits.
pub(super) const LONGEST: usize = 512;

/// The kinds of digests, those of `sum` and `cksum` among them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Bsd,
    Sysv,
    Crc,
    Crc32b,
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    /// One of those four, by its length.
    Sha2,
    Sha3,
    Blake2b,
    Sm3,
}

impl Kind {
    /// Whether it is a short checksum, which `cksum` writes as a number and does not check.
    pub(super) const fn is_short(self) -> bool {
        matches!(self, Self::Bsd | Self::Sysv | Self::Crc | Self::Crc32b)
    }

    /// Whether its length is asked for.
    pub(super) const fn has_lengths(self) -> bool {
        matches!(self, Self::Sha2 | Self::Sha3 | Self::Blake2b)
    }

    /// Its name in a line with a tag, but for a length behind it. @param bits: its length.
    pub(super) const fn tag(self, bits: usize) -> &'static str {
        match self {
            Self::Bsd => "BSD",
            Self::Sysv => "SYSV",
            Self::Crc => "CRC",
            Self::Crc32b => "CRC32B",
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA1",
            Self::Sha224 => "SHA224",
            Self::Sha256 => "SHA256",
            Self::Sha384 => "SHA384",
            Self::Sha512 => "SHA512",
            Self::Sha2 => match bits {
                224 => "SHA224",
                256 => "SHA256",
                384 => "SHA384",
                _ => "SHA512",
            },
            Self::Sha3 => "SHA3",
            Self::Blake2b => "BLAKE2b",
            Self::Sm3 => "SM3",
        }
    }

    /// How many bits it has, where that is not asked for; the most there can be otherwise.
    pub(super) const fn bits(self) -> usize {
        match self {
            Self::Bsd | Self::Sysv => 16,
            Self::Crc | Self::Crc32b => 32,
            Self::Md5 => 128,
            Self::Sha1 => 160,
            Self::Sha224 => 224,
            Self::Sha256 | Self::Sm3 => 256,
            Self::Sha384 => 384,
            Self::Sha512 | Self::Sha2 | Self::Sha3 | Self::Blake2b => LONGEST,
        }
    }
}

/// What came of a file.
#[derive(Debug)]
pub(super) struct Sum {
    pub(super) digest: Vec<u8>,
    /// How many bytes were read.
    pub(super) length: u64,
}

/// A digest being made.
pub(super) enum Work {
    Bsd(u32),
    Sysv(u32),
    Crc(Crc),
    Crc32b(crc32fast::Hasher),
    Md5(Md5),
    Sm3(Sm3),
    Sha512(Box<Sha512>),
    Blake2b(Box<blake2b_simd::State>),
    Other(Box<dyn DynDigest>),
}

impl Work {
    /// @param kind: which digest. @param bits: its length.
    pub(super) fn new(kind: Kind, bits: usize) -> Self {
        Self::Other(match (kind, bits) {
            (Kind::Bsd, _) => return Self::Bsd(0),
            (Kind::Sysv, _) => return Self::Sysv(0),
            (Kind::Crc, _) => return Self::Crc(Crc::new()),
            (Kind::Crc32b, _) => return Self::Crc32b(crc32fast::Hasher::new()),
            (Kind::Blake2b, _) => return Self::Blake2b(Box::new(blake2b_simd::Params::new().hash_length(bits / 8).to_state())),
            (Kind::Md5, _) => return Self::Md5(Md5::new()),
            (Kind::Sm3, _) => return Self::Sm3(Sm3::new()),
            (Kind::Sha1, _) => Box::<sha1::Sha1>::default(),
            (Kind::Sha224, _) | (Kind::Sha2, 224) => Box::<sha2::Sha224>::default(),
            (Kind::Sha256, _) | (Kind::Sha2, 256) => Box::<sha2::Sha256>::default(),
            (Kind::Sha384, _) | (Kind::Sha2, 384) => return Self::Sha512(Box::new(Sha512::new_384())),
            (Kind::Sha512 | Kind::Sha2, _) => return Self::Sha512(Box::new(Sha512::new())),
            (Kind::Sha3, 224) => Box::<sha3::Sha3_224>::default(),
            (Kind::Sha3, 256) => Box::<sha3::Sha3_256>::default(),
            (Kind::Sha3, 384) => Box::<sha3::Sha3_384>::default(),
            (Kind::Sha3, _) => Box::<sha3::Sha3_512>::default(),
        })
    }

    /// @param bytes: what comes next.
    pub(super) fn take(&mut self, bytes: &[u8]) {
        match self {
            Self::Bsd(sum) => *sum = bytes.iter().fold(*sum, |sum, byte| ((sum >> 1) + ((sum & 1) << 15) + u32::from(*byte)) & 0xffff),
            Self::Sysv(sum) => *sum = bytes.iter().fold(*sum, |sum, byte| sum.wrapping_add(u32::from(*byte))),
            Self::Crc(crc) => crc.update(bytes),
            Self::Crc32b(crc) => crc.update(bytes),
            Self::Md5(md5) => md5.update(bytes),
            Self::Sm3(sm3) => sm3.update(bytes),
            Self::Sha512(sha512) => sha512.update(bytes),
            Self::Blake2b(state) => {
                state.update(bytes);
            }
            Self::Other(digest) => digest.update(bytes),
        }
    }

    /// The digest, a number as its bytes, the highest first. @param length: how many bytes there were.
    pub(super) fn end(self, length: u64) -> Sum {
        let digest = match self {
            Self::Bsd(sum) => sum.to_be_bytes()[2..].to_vec(),
            Self::Sysv(sum) => {
                let once = (sum & 0xffff) + (sum >> 16);
                ((once & 0xffff) + (once >> 16)).to_be_bytes()[2..].to_vec()
            }
            Self::Crc(mut crc) => {
                let bytes = length.to_le_bytes();
                crc.update(&bytes[..bytes.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1)]);
                crc.finish().to_be_bytes().to_vec()
            }
            Self::Crc32b(crc) => crc.finalize().to_be_bytes().to_vec(),
            Self::Md5(md5) => md5.finish().to_vec(),
            Self::Sm3(sm3) => sm3.finish().to_vec(),
            Self::Sha512(sha512) => sha512.finish(),
            Self::Blake2b(state) => state.finalize().as_bytes().to_vec(),
            Self::Other(digest) => digest.finalize().into_vec(),
        };
        Sum { digest, length }
    }
}

/// The digest of what a reader gives. @param from: reads into the room it is given. @param room: that room. @param kind: which digest. @param bits: its length.
pub(super) fn sum(mut from: impl FnMut(&mut [u8]) -> io::Result<usize>, room: &mut [u8], kind: Kind, bits: usize) -> io::Result<Sum> {
    let (mut work, mut length) = (Work::new(kind, bits), 0);
    loop {
        let got = match from(room) {
            Ok(0) => return Ok(work.end(length)),
            Ok(got) => got,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        work.take(&room[..got]);
        length += got as u64;
    }
}
