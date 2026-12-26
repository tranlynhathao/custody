//! Admitting a camera whose key is in a TPM, the part that whoever admits it does: the service,
//! and a witness for itself. Three things are tried: the TPM's endorsement certificate is signed
//! by a trusted maker; an attestation key sits in the TPM of that certificate (only that TPM can
//! open a secret sealed to both, `TPM2_MakeCredential`); and the attestation key certifies that
//! the camera's key is in the same TPM and cannot leave it.
//!
//! The second step is a conversation with the chip. Nobody can repeat it from a record, so a
//! verifier believes it only from someone it trusts.

use crate::camera::{CameraKey, Reading};
use crate::entry::TpmEvidence;
use crate::note::WitnessKey;
use crate::tpm;
use aes::cipher::{AsyncStreamCipher, KeyIvInit};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use hmac::{Hmac, Mac};
use rsa::rand_core::CryptoRngCore;
use rsa::{Oaep, RsaPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What a camera asks with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ask {
    pub name: String,
    pub ek_certificate: String,
    pub attestation_key: String,
}

/// A secret that only the camera's TPM can open.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Challenge {
    pub id: String,
    pub credential: String,
}

/// What the camera sends back.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    pub secret: String,
    pub camera_key: String,
    pub certify: String,
    pub signature: String,
    /// The camera key's time attestation over the SHA-256 of the challenge's id, and its
    /// signature.
    pub time: String,
    pub time_signature: String,
    /// Statements of witnesses that tried the chip themselves.
    #[serde(default)]
    pub witnessed: Vec<String>,
}

/// TCG TPM 2.0 Part 1, 11.4.10: key derivation with HMAC-SHA256 in counter mode.
fn kdfa(key: &[u8], label: &str, context: &[u8], bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for counter in 1u32.. {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key");
        mac.update(&counter.to_be_bytes());
        mac.update(label.as_bytes());
        mac.update(&[0]);
        mac.update(context);
        mac.update(&(bytes as u32 * 8).to_be_bytes());
        out.extend_from_slice(&mac.finalize().into_bytes());
        if out.len() >= bytes {
            break;
        }
    }
    out.truncate(bytes);
    out
}

fn with_length(data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(data);
    out
}

/// `TPM2_MakeCredential` without a TPM (Part 1, 24): a secret that only the TPM with `ek` can
/// read, and only for the key named `name` loaded in it. In the file format of `tpm2-tools`.
fn seal(
    rng: &mut impl CryptoRngCore,
    ek: &RsaPublicKey,
    name: &[u8],
    secret: &[u8],
) -> Option<Vec<u8>> {
    let mut seed = [0; 32];
    rng.fill_bytes(&mut seed);
    let sealed_seed = ek
        .encrypt(rng, Oaep::new_with_label::<Sha256, _>("IDENTITY\0"), &seed)
        .ok()?;
    let mut identity = with_length(secret);
    let symmetric = kdfa(&seed, "STORAGE", name, 16);
    cfb_mode::Encryptor::<aes::Aes128>::new_from_slices(&symmetric, &[0; 16])
        .expect("a key and a block of 16 bytes")
        .encrypt(&mut identity);
    let integrity = kdfa(&seed, "INTEGRITY", &[], 32);
    let mut mac = Hmac::<Sha256>::new_from_slice(&integrity).expect("HMAC takes any key");
    mac.update(&identity);
    mac.update(name);
    let mut credential = with_length(&mac.finalize().into_bytes());
    credential.extend_from_slice(&identity);
    let mut file = 0xbadc_c0de_u32.to_be_bytes().to_vec();
    file.extend_from_slice(&1u32.to_be_bytes());
    file.extend_from_slice(&with_length(&credential));
    file.extend_from_slice(&with_length(&sealed_seed));
    Some(file)
}

type Refused = &'static str;

fn bytes(field: &str) -> Result<Vec<u8>, Refused> {
    B64.decode(field).map_err(|_| "a field is not base64")
}

/// The first half: checks the TPM's certificate and seals a secret to it. Returns the sealed
/// credential and the SHA-256, in hex, of the secret to expect.
pub fn challenge(
    rng: &mut impl CryptoRngCore,
    makers: &[Vec<u8>],
    ask: &Ask,
) -> Result<(Vec<u8>, String), Refused> {
    if ask.name.len() > 200 || CameraKey::parse(&named(&ask.name, &probe())).is_none() {
        return Err("a camera's name is at most 200 bytes, without spaces or plus signs");
    }
    let certificate = bytes(&ask.ek_certificate)?;
    if !makers.iter().any(|ca| tpm::signed_by(&certificate, ca)) {
        return Err("the TPM's certificate is not signed by a trusted maker");
    }
    let ek = tpm::rsa_key(&certificate).ok_or("the endorsement key is not RSA")?;
    let area = bytes(&ask.attestation_key)?;
    if !tpm::Public::parse(&area).is_some_and(|k| k.stays_in_its_tpm()) {
        return Err("the attestation key is not one that stays in its TPM");
    }
    let mut secret = [0; 32];
    rng.fill_bytes(&mut secret);
    let credential =
        seal(rng, &ek, &tpm::name(&area), &secret).ok_or("the endorsement key cannot be used")?;
    Ok((credential, hex::encode(Sha256::digest(secret))))
}

/// Any point of the curve: the generator, to try a name with.
fn probe() -> [u8; 65] {
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    let point = p256::AffinePoint::GENERATOR.to_encoded_point(false);
    point.as_bytes().try_into().expect("an uncompressed point")
}

fn named(name: &str, point: &[u8; 65]) -> String {
    CameraKey::Tpm {
        name: name.to_string(),
        point: *point,
    }
    .encode()
}

/// A camera that passed.
pub struct Admitted {
    pub camera: CameraKey,
    /// `before` holds the TPM's clock at admission, and `time_ms` of whoever admitted it.
    pub evidence: TpmEvidence,
}

/// The second half: the secret came back, and the camera's key is certified.
pub fn admit(
    ask: &Ask,
    secret_sha256: &str,
    answer: &Answer,
    now_ms: u64,
) -> Result<Admitted, Refused> {
    if hex::encode(Sha256::digest(bytes(&answer.secret)?)) != secret_sha256 {
        return Err("the TPM did not open the secret: the attestation key is not in it");
    }
    let attester =
        tpm::Public::parse(&bytes(&ask.attestation_key)?).ok_or("bad attestation key")?;
    let area = bytes(&answer.camera_key)?;
    let camera = tpm::Public::parse(&area)
        .filter(tpm::Public::stays_in_its_tpm)
        .ok_or("the camera's key is not one that stays in its TPM")?;
    let certify = bytes(&answer.certify)?;
    let signature = tpm::signature(&bytes(&answer.signature)?).ok_or("bad signature")?;
    let certified = tpm::Attest::parse(&certify).is_some_and(|a| {
        a.attested
            == tpm::Attested::Certify {
                name: tpm::name(&area),
            }
    }) && tpm::signed(&attester.point, &certify, &signature);
    if !certified {
        return Err("the attestation key did not certify this key");
    }
    let time = bytes(&answer.time)?;
    let time_signature = tpm::signature(&bytes(&answer.time_signature)?).ok_or("bad signature")?;
    let reading = tpm::Attest::parse(&time)
        .filter(|a| {
            a.attested == tpm::Attested::Time
                && a.extra == Sha256::digest(answer.id.as_bytes()).as_slice()
                && tpm::signed(&camera.point, &time, &time_signature)
        })
        .ok_or("the camera's key did not sign the time")?;
    Ok(Admitted {
        camera: CameraKey::Tpm {
            name: ask.name.clone(),
            point: camera.point,
        },
        evidence: TpmEvidence {
            ek_certificate: ask.ek_certificate.clone(),
            attestation_key: ask.attestation_key.clone(),
            camera_key: answer.camera_key.clone(),
            certify: answer.certify.clone(),
            signature: B64.encode(signature),
            witnessed: answer.witnessed.clone(),
            before: Reading {
                time_ms: now_ms,
                clock: reading.clock.clock,
                resets: reading.clock.resets,
            },
        },
    })
}

const CHIP: &str = "custody-chip/v1\n";

/// What a witness that admitted a camera signs: the camera's key and its TPM's certificate.
pub fn chip_statement(camera: &CameraKey, certificate: &[u8]) -> String {
    format!(
        "{CHIP}{}\n{}\n",
        camera.encode(),
        hex::encode(Sha256::digest(certificate))
    )
}

/// The name of the first of these witnesses that says, in one of `statements`, that it tried the
/// chip of this camera.
pub fn vouched(
    statements: &[String],
    witnesses: &[WitnessKey],
    camera: &CameraKey,
    certificate: &[u8],
) -> Option<String> {
    let expected = chip_statement(camera, certificate);
    witnesses
        .iter()
        .find(|w| {
            statements
                .iter()
                .any(|s| w.open_statement(s).is_ok_and(|text| text == expected))
        })
        .map(|w| w.name().to_string())
}
