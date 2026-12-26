//! The TPM structures, as a TPM wrote them: these bytes come from swtpm 0.10.1 and tpm2-tools
//! 5.7 run on a GitHub runner. And the clock checks, with links signed by a key that
//! stands in for a TPM.

use custody_core::camera::{sha256_hex, since, tpm_note, CameraKey, Chain, Link, Reading, Since};
use custody_core::tpm::{
    certificates, name, signature, signed, signed_by, Attest, Attested, Public,
};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use sha2::{Digest, Sha256};

const ATTESTATION_PUBLIC: &str = "00580023000b00050072000000100018000b000300100020bb0c1c2691fb3666d2b390e8abf9c12710b87513e0860b82e5cc43ffe597781900200eed1f0087ce5e38e2e097e8431c28f1f249cbdc5560a5714b0e6cdc19d49d34";
const CAMERA_PUBLIC: &str = "00580023000b00050472000000100018000b000300100020990a3838851e5ce64510b73eb05542ce3ad4dd143310382a899ec2f3ca5b1a890020faa3eed6733d1033fc137e591c8aca3a9db1fff97664a532cf10f37d4ad420e3";
const CERTIFY: &str = "ff54434780170022000b92d2d6776c7d5345e611ca54583150cc115e1ccae64ccbd5a1febc47742ad96f000400ff55aa000000000000018e00000002000000000120240125001200000022000b32a246b202ad1d43d80184d892b0b22cf182b6916c7f81b433d6e9904a1cea9b0022000b9cc3ff481c95da947b8aad291f33b9a265367131b92156ba5f74c39d1f45a3c9";
const CERTIFY_SIGNATURE: &str = "0018000b00202c1858c62390e719d1f6f41f649d74e40669ee4935b09a49ad6f79639f51dbf40020288437720a9713db13611f29c217c07fb25cf84dc685477c68f5560451660463";
const TIME: &str = "ff54434780190022000b9cc3ff481c95da947b8aad291f33b9a265367131b92156ba5f74c39d1f45a3c900202cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b982400000000000001a80000000200000000012024012500120000000000000000009600000000000001a80000000200000000012024012500120000";
const TIME_SIGNATURE: &str = "0018000b0020fb0c6c0e673f8ea2667453d5d43a7f221c16e61e918248cbd3db1557deb5c2ea0020a3783d3a76443c05b9a0aedbd15cb615c2c5c1ef814c6c1761966cb286aebf5e";

fn bytes(text: &str) -> Vec<u8> {
    hex::decode(text).unwrap()
}

/// The area inside a `TPM2B_PUBLIC`.
fn area(public: &str) -> Vec<u8> {
    bytes(public)[2..].to_vec()
}

#[test]
fn reads_what_a_tpm_wrote() {
    let attestation = Public::parse(&area(ATTESTATION_PUBLIC)).unwrap();
    let camera = Public::parse(&area(CAMERA_PUBLIC)).unwrap();
    assert!(attestation.stays_in_its_tpm() && camera.stays_in_its_tpm());

    let certify = bytes(CERTIFY);
    let statement = Attest::parse(&certify).unwrap();
    let certified = Attested::Certify {
        name: name(&area(CAMERA_PUBLIC)),
    };
    assert_eq!(statement.attested, certified);
    let by = signature(&bytes(CERTIFY_SIGNATURE)).unwrap();
    assert!(signed(&attestation.point, &certify, &by));
    assert!(!signed(&camera.point, &certify, &by));

    let time = bytes(TIME);
    let reading = Attest::parse(&time).unwrap();
    assert_eq!(reading.attested, Attested::Time);
    assert_eq!(reading.extra, Sha256::digest(b"hello").as_slice());
    assert_eq!(
        (
            reading.clock.clock,
            reading.clock.resets,
            reading.clock.safe
        ),
        (424, 2, true)
    );
    let by = signature(&bytes(TIME_SIGNATURE)).unwrap();
    assert!(signed(&camera.point, &time, &by));
    let mut altered = time.clone();
    altered[60] ^= 1;
    assert!(!signed(&camera.point, &altered, &by));
}

#[test]
fn refuses_keys_that_could_leave_and_structures_cut_short() {
    let mut free = area(CAMERA_PUBLIC);
    free[7] &= !2; // fixedTPM
    assert!(!Public::parse(&free).unwrap().stays_in_its_tpm());
    for cut in 0..area(CAMERA_PUBLIC).len() {
        assert!(Public::parse(&area(CAMERA_PUBLIC)[..cut]).is_none());
    }
    for cut in 0..bytes(TIME).len() {
        assert!(Attest::parse(&bytes(TIME)[..cut]).is_none());
    }
}

#[test]
fn a_certificate_is_the_makers_or_it_is_not() {
    let ek = include_bytes!("data/ek.der").to_vec();
    let maker = certificates(include_bytes!("data/maker.pem")).unwrap();
    let other = certificates(include_bytes!("data/other.pem")).unwrap();
    assert!(signed_by(&ek, &maker[0]));
    // A TPM pads the certificate it stores.
    assert!(signed_by(&[ek.clone(), vec![0xff; 64]].concat(), &maker[0]));
    assert!(!signed_by(&ek, &other[0]));
    let mut altered = ek.clone();
    let middle = altered.len() / 2;
    altered[middle] ^= 1;
    assert!(!signed_by(&altered, &maker[0]));
    for cut in 0..ek.len() {
        assert!(!signed_by(&ek[..cut], &maker[0]));
    }
    assert!(certificates(b"not one").is_none());
}

/// Signs as the TPM does: a time attestation with the link's hash beside it.
struct Stand {
    key: SigningKey,
    camera: CameraKey,
}

impl Stand {
    fn new() -> Self {
        let key = SigningKey::from_slice(&[9; 32]).unwrap();
        let point = key.verifying_key().to_encoded_point(false);
        let camera = CameraKey::Tpm {
            name: "camera.example/unit7".into(),
            point: point.as_bytes().try_into().unwrap(),
        };
        Self { key, camera }
    }

    fn attest(text: &str, clock: u64, resets: u32, safe: bool) -> Vec<u8> {
        let mut clock_info = clock.to_be_bytes().to_vec();
        clock_info.extend(resets.to_be_bytes());
        clock_info.extend(0u32.to_be_bytes());
        clock_info.push(u8::from(safe));
        let mut a = 0xff54_4347u32.to_be_bytes().to_vec();
        a.extend(0x8019u16.to_be_bytes());
        a.extend(0u16.to_be_bytes()); // signer
        a.extend(32u16.to_be_bytes());
        a.extend(Sha256::digest(text.as_bytes()));
        a.extend(&clock_info);
        a.extend(1u64.to_be_bytes()); // firmware
        a.extend(clock.to_be_bytes());
        a.extend(&clock_info);
        a.extend(1u64.to_be_bytes());
        a
    }

    /// A recording with these readings: the camera's clock and the TPM's, in milliseconds.
    fn record(&self, readings: &[(u64, u64, u32, bool)]) -> Vec<String> {
        let mut prev = None;
        readings
            .iter()
            .enumerate()
            .map(|(seq, &(time_ms, clock, resets, safe))| {
                let link = Link {
                    recording: "r1".into(),
                    seq: seq as u32,
                    time_ms,
                    size: 1,
                    sha256: sha256_hex(b"x"),
                    prev: prev.clone(),
                    last: false,
                };
                let attest = Self::attest(&link.text(), clock, resets, safe);
                let made: Signature = self.key.sign(&attest);
                let note =
                    tpm_note(&self.camera, &link.text(), &attest, &made.to_bytes().into()).unwrap();
                prev = Some(sha256_hex(note.as_bytes()));
                note
            })
            .collect()
    }

    fn chain(&self, readings: &[(u64, u64, u32, bool)]) -> Chain {
        let mut chain = Chain::default();
        for note in self.record(readings) {
            chain.push(&note, &self.camera).unwrap();
        }
        chain
    }
}

#[test]
fn a_tpm_key_is_written_and_read_like_any_other() {
    let stand = Stand::new();
    assert_eq!(
        CameraKey::parse(&stand.camera.encode()),
        Some(stand.camera.clone())
    );
    let note = stand.record(&[(1000, 50, 1, true)]).remove(0);
    let (link, clock) = Link::open(&note, &stand.camera).unwrap();
    assert_eq!((link.seq, clock.unwrap().clock), (0, 50));
    // The same words under a signature over other words.
    let altered = note.replace("\"time_ms\":1000", "\"time_ms\":1001");
    assert!(Link::open(&altered, &stand.camera).is_none());
}

#[test]
fn a_clock_that_does_not_keep_with_the_tpm_is_noticed() {
    let stand = Stand::new();
    let honest = stand.chain(&[
        (100_000, 5_000, 1, true),
        (101_100, 6_000, 1, true),
        (102_000, 7_000, 1, true),
    ]);
    assert_eq!(honest.disagrees, None);
    let set_back = stand.chain(&[(100_000, 5_000, 1, true), (41_000, 6_000, 1, true)]);
    assert!(set_back
        .disagrees
        .unwrap()
        .contains("-59 s while its TPM counted 1 s"));
    let jumped = stand.chain(&[(100_000, 5_000, 1, true), (700_000, 6_000, 1, true)]);
    assert!(jumped.disagrees.is_some());
    let restarted = stand.chain(&[(100_000, 5_000, 1, true), (101_000, 6_000, 2, true)]);
    assert!(restarted.disagrees.unwrap().contains("started again"));
    assert!(stand.chain(&[(1, 1, 1, false)]).unsafe_clock);
}

#[test]
fn a_clock_turned_back_between_recordings_is_noticed() {
    let at = |time_ms, clock| Reading {
        time_ms,
        clock,
        resets: 1,
    };
    let seen = at(1_000_000_000, 500_000);
    // An hour of running later, by the TPM.
    let hour = 3_600_000;
    assert_eq!(
        since(seen, at(seen.time_ms + hour, seen.clock + hour)),
        Since::Kept
    );
    // More may pass than the TPM counts: it was switched off.
    assert_eq!(
        since(seen, at(seen.time_ms + 24 * hour, seen.clock + hour)),
        Since::Kept
    );
    let back = since(seen, at(seen.time_ms - hour, seen.clock + hour));
    assert!(matches!(back, Since::TurnedBack(why) if why.contains("turned back")));
    // A TPM that lost power may count from earlier: the two cannot be compared, and that is
    // not the same as agreeing.
    assert_eq!(since(seen, at(0, seen.clock - 1)), Since::Unknown);
}
