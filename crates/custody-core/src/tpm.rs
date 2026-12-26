//! The little of TPM 2.0 that a verifier needs: public areas, attestations and signatures as a
//! TPM writes them (TCG, TPM 2.0 Part 2), and the endorsement certificate its maker signed.
//! Nothing here talks to a TPM.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use rsa::pkcs8::DecodePublicKey;
use rsa::RsaPublicKey;
use sha2::{Digest, Sha256};

const ALG_ECC: u16 = 0x0023;
const ALG_SHA256: u16 = 0x000b;
const ALG_ECDSA: u16 = 0x0018;
const ALG_NULL: u16 = 0x0010;
const CURVE_P256: u16 = 0x0003;
/// Marks a structure the TPM made itself: a restricted key signs nothing else that starts so.
const GENERATED: u32 = 0xff54_4347;
const ATTEST_CERTIFY: u16 = 0x8017;
const ATTEST_TIME: u16 = 0x8019;

const FIXED_TPM: u32 = 1 << 1;
const FIXED_PARENT: u32 = 1 << 4;
const SENSITIVE_DATA_ORIGIN: u32 = 1 << 5;
const RESTRICTED: u32 = 1 << 16;
const DECRYPT: u32 = 1 << 17;
const SIGN: u32 = 1 << 18;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_be_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_be_bytes)
    }

    /// A `TPM2B`: two bytes of length, then that many.
    fn sized(&mut self) -> Option<&'a [u8]> {
        let n = self.u16()?;
        self.take(n.into())
    }

    fn expect(&mut self, value: u16) -> Option<()> {
        (self.u16()? == value).then_some(())
    }
}

/// The public area (`TPMT_PUBLIC`) of an ECDSA P-256 signing key.
pub struct Public {
    pub attributes: u32,
    /// The uncompressed point: 4, x, y.
    pub point: [u8; 65],
}

impl Public {
    /// Takes only the one kind of key a camera and its attestation key have.
    pub fn parse(area: &[u8]) -> Option<Self> {
        let mut r = Reader(area);
        r.expect(ALG_ECC)?;
        r.expect(ALG_SHA256)?;
        let attributes = r.u32()?;
        r.sized()?; // authorisation policy
        r.expect(ALG_NULL)?; // no symmetric algorithm
        r.expect(ALG_ECDSA)?;
        r.expect(ALG_SHA256)?;
        r.expect(CURVE_P256)?;
        r.expect(ALG_NULL)?; // no key derivation
        let (x, y) = (r.sized()?, r.sized()?);
        if x.len() > 32 || y.len() > 32 || !r.0.is_empty() {
            return None;
        }
        let mut point = [0; 65];
        point[0] = 4;
        point[33 - x.len()..33].copy_from_slice(x);
        point[65 - y.len()..].copy_from_slice(y);
        Some(Self { attributes, point })
    }

    /// Made inside its TPM, unable to leave it, and unable to sign a structure that only the
    /// TPM may make.
    pub fn stays_in_its_tpm(&self) -> bool {
        let wanted = FIXED_TPM | FIXED_PARENT | SENSITIVE_DATA_ORIGIN | RESTRICTED | SIGN;
        self.attributes & wanted == wanted && self.attributes & DECRYPT == 0
    }
}

/// How a TPM refers to a key: its hash algorithm and the hash of its public area.
pub fn name(area: &[u8]) -> Vec<u8> {
    let mut name = ALG_SHA256.to_be_bytes().to_vec();
    name.extend_from_slice(&Sha256::digest(area));
    name
}

/// The TPM's own clock: milliseconds it has been powered, never set back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub clock: u64,
    /// How often the machine has started again.
    pub resets: u32,
    pub restarts: u32,
    /// False after the power went without warning: the clock may then repeat values.
    pub safe: bool,
}

fn clock(r: &mut Reader) -> Option<Clock> {
    Some(Clock {
        clock: r.u64()?,
        resets: r.u32()?,
        restarts: r.u32()?,
        safe: match r.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        },
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Attested {
    /// A key with this name is loaded in the same TPM.
    Certify { name: Vec<u8> },
    /// What the clock said.
    Time,
}

/// A `TPMS_ATTEST`, as far as it is used here.
pub struct Attest {
    /// What the caller asked the TPM to sign along with it.
    pub extra: Vec<u8>,
    pub clock: Clock,
    pub attested: Attested,
}

impl Attest {
    pub fn parse(data: &[u8]) -> Option<Self> {
        let mut r = Reader(data);
        if r.u32()? != GENERATED {
            return None;
        }
        let kind = r.u16()?;
        r.sized()?; // the signer's name
        let extra = r.sized()?.to_vec();
        let header = clock(&mut r)?;
        r.u64()?; // firmware version
        let attested = match kind {
            ATTEST_CERTIFY => {
                let name = r.sized()?.to_vec();
                r.sized()?; // qualified name
                Attested::Certify { name }
            }
            ATTEST_TIME => {
                r.u64()?; // time since this start
                clock(&mut r)?;
                r.u64()?;
                Attested::Time
            }
            _ => return None,
        };
        r.0.is_empty().then_some(Self {
            extra,
            clock: header,
            attested,
        })
    }
}

/// The two numbers of an ECDSA signature, from a `TPMT_SIGNATURE`.
pub fn signature(data: &[u8]) -> Option<[u8; 64]> {
    let mut r = Reader(data);
    r.expect(ALG_ECDSA)?;
    r.expect(ALG_SHA256)?;
    let (a, b) = (r.sized()?, r.sized()?);
    if a.len() > 32 || b.len() > 32 || !r.0.is_empty() {
        return None;
    }
    let mut both = [0; 64];
    both[32 - a.len()..32].copy_from_slice(a);
    both[64 - b.len()..].copy_from_slice(b);
    Some(both)
}

/// Whether the key at `point` signed `message` (ECDSA over its SHA-256).
pub fn signed(point: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (
        VerifyingKey::from_sec1_bytes(point),
        Signature::from_slice(signature),
    ) else {
        return false;
    };
    key.verify(message, &signature).is_ok()
}

/// One DER value.
struct Der<'a> {
    tag: u8,
    contents: &'a [u8],
    whole: &'a [u8],
    /// What follows it.
    rest: &'a [u8],
}

fn der(data: &[u8]) -> Option<Der<'_>> {
    let (&tag, after) = data.split_first()?;
    let (&first, mut after) = after.split_first()?;
    let mut len = usize::from(first);
    if first & 0x80 != 0 {
        let bytes = usize::from(first & 0x7f);
        if bytes == 0 || bytes > 3 {
            return None;
        }
        let (digits, rest) = after.split_at_checked(bytes)?;
        len = digits.iter().fold(0, |n, &d| n << 8 | usize::from(d));
        after = rest;
    }
    let (contents, rest) = after.split_at_checked(len)?;
    let whole = &data[..data.len() - rest.len()];
    Some(Der {
        tag,
        contents,
        whole,
        rest,
    })
}

/// The value at the start of `data`, if it has this tag.
fn tagged(data: &[u8], tag: u8) -> Option<Der<'_>> {
    der(data).filter(|d| d.tag == tag)
}

const SEQUENCE: u8 = 0x30;
/// sha256WithRSAEncryption, 1.2.840.113549.1.1.11.
const RSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];

struct Certificate<'a> {
    signed: &'a [u8],
    algorithm: &'a [u8],
    signature: &'a [u8],
    public_key: &'a [u8],
}

/// The parts of an X.509 certificate that are checked here. Bytes after it are ignored: a TPM
/// pads the certificate it stores.
fn certificate(data: &[u8]) -> Option<Certificate<'_>> {
    let outer = tagged(data, SEQUENCE)?;
    let body = tagged(outer.contents, SEQUENCE)?;
    let algorithm = tagged(body.rest, SEQUENCE)?;
    let bits = tagged(algorithm.rest, 0x03)?;
    let signature = bits
        .contents
        .split_first()
        .filter(|(unused, _)| **unused == 0)?
        .1;
    // version, serial number, algorithm, issuer, validity, subject, then the key.
    let first = der(body.contents)?;
    let before_key = if first.tag == 0xa0 { 5 } else { 4 };
    let mut rest = first.rest;
    for _ in 0..before_key {
        rest = der(rest)?.rest;
    }
    Some(Certificate {
        signed: body.whole,
        algorithm: tagged(algorithm.contents, 0x06)?.contents,
        signature,
        public_key: tagged(rest, SEQUENCE)?.whole,
    })
}

/// The RSA key a certificate is for.
pub fn rsa_key(certificate_der: &[u8]) -> Option<RsaPublicKey> {
    RsaPublicKey::from_public_key_der(certificate(certificate_der)?.public_key).ok()
}

/// Whether `issuer` signed `certificate_der`, with RSA and SHA-256. Dates are not looked at.
pub fn signed_by(certificate_der: &[u8], issuer: &[u8]) -> bool {
    let (Some(made), Some(by)) = (certificate(certificate_der), rsa_key(issuer)) else {
        return false;
    };
    made.algorithm == RSA_SHA256
        && by
            .verify(
                rsa::Pkcs1v15Sign::new::<Sha256>(),
                &Sha256::digest(made.signed),
                made.signature,
            )
            .is_ok()
}

/// The certificates in a PEM file, or the one of a DER file.
pub fn certificates(file: &[u8]) -> Option<Vec<Vec<u8>>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    let found = match std::str::from_utf8(file) {
        Ok(text) if text.contains(BEGIN) => text
            .split(BEGIN)
            .skip(1)
            .map(|block| {
                let base64: String = block.split("-----END").next()?.split_whitespace().collect();
                B64.decode(base64).ok()
            })
            .collect::<Option<Vec<_>>>()?,
        _ => vec![file.to_vec()],
    };
    found
        .iter()
        .all(|c| certificate(c).is_some())
        .then_some(found)
}
