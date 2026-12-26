//! A bundle is everything needed to check some items without the service.

use crate::camera::{since, CameraKey, Chain, Link, Since};
use crate::content::ContentDigest;
use crate::enrol;
use crate::entry::{Capture, Entry, Event, FileRecord, TpmEvidence};
use crate::merkle::{leaf_hash, verify_consistency, verify_inclusion, Hash, Tree};
use crate::note::{Checkpoint, VerifierKey, WitnessKey};
use crate::tpm;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const FORMAT: &str = "custody-bundle/1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub format: String,
    pub scope: Scope,
    pub log_key: String,
    pub checkpoint: String,
    pub entries: Vec<BundleEntry>,
    #[serde(default)]
    pub items: Vec<BundleItem>,
    /// Proofs that the tree of the checkpoint extends older trees.
    #[serde(default)]
    pub consistency: Vec<Consistency>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Scope {
    /// Chosen items. Each history must end with the entry of this export.
    Export { export_id: String },
    /// Every entry of the log.
    Log,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleEntry {
    pub index: u64,
    pub data: String,
    #[serde(default)]
    pub proof: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleItem {
    pub item: String,
    /// `content/<item>`, or absent when the file is not part of the bundle.
    pub path: Option<String>,
    /// The links a camera signed, one for each second of the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consistency {
    pub old_size: u64,
    pub proof: Vec<String>,
}

pub fn encode_proof(proof: &[Hash]) -> Vec<String> {
    proof.iter().map(|h| B64.encode(h)).collect()
}

fn decode_proof(proof: &[String]) -> Option<Vec<Hash>> {
    proof
        .iter()
        .map(|p| B64.decode(p).ok()?.try_into().ok())
        .collect()
}

pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    /// Nothing is wrong, but something was not checked.
    Note,
    Fail,
}

#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    pub status: Status,
    /// Stable name of the check, shared with the JavaScript verifier.
    pub check: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub size: u64,
    pub root: String,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.findings.iter().all(|f| f.status != Status::Fail)
    }

    pub fn failed(&self) -> BTreeSet<&'static str> {
        self.findings
            .iter()
            .filter(|f| f.status == Status::Fail)
            .map(|f| f.check)
            .collect()
    }

    fn add(&mut self, status: Status, check: &'static str, detail: impl Into<String>) {
        self.findings.push(Finding {
            status,
            check,
            detail: detail.into(),
        });
    }

    fn check(
        &mut self,
        ok: bool,
        check: &'static str,
        pass: impl Into<String>,
        fail: impl Into<String>,
    ) {
        if ok {
            self.add(Status::Pass, check, pass);
        } else {
            self.add(Status::Fail, check, fail);
        }
    }
}

#[derive(Default)]
pub struct Options<'a> {
    /// Verifier key obtained independently of the bundle.
    pub pinned_key: Option<&'a str>,
    /// A checkpoint the reader saw earlier or received from someone else.
    pub seen_checkpoint: Option<&'a str>,
    /// Verifier keys of witnesses, each of which must have cosigned the checkpoint, unless a
    /// quorum is given.
    pub witnesses: &'a [String],
    /// How many of the witnesses must have cosigned.
    pub quorum: Option<usize>,
    /// Verifier keys of the cameras that are trusted to have recorded.
    pub cameras: &'a [String],
    /// Certificates (DER) of the TPM makers that are trusted to have signed endorsement keys.
    pub tpm_makers: &'a [Vec<u8>],
    /// Signed links that a camera sent elsewhere while it recorded, as a witness holds them.
    /// Each must be in the bundle: what the camera signed, the service did not drop.
    pub heard: &'a [String],
    /// For each recording whose file is in the bundle, the hash of every piece its links name:
    /// see [`piece_sizes`] and [`crate::camera::Pieces`].
    pub pieces: Option<&'a BTreeMap<String, Vec<String>>>,
}

/// `contents` holds the digest of every file found in the bundle, by item, computed with the
/// chunk size that [`chunk_sizes`] returns for it.
pub fn verify(
    bundle: &Bundle,
    contents: &BTreeMap<String, ContentDigest>,
    options: &Options,
) -> Report {
    let mut report = Report::default();
    if bundle.format != FORMAT {
        report.add(
            Status::Fail,
            "format",
            format!("unknown format {:?}", bundle.format),
        );
        return report;
    }
    let key = match VerifierKey::parse(options.pinned_key.unwrap_or(&bundle.log_key)) {
        Ok(k) => k,
        Err(e) => {
            report.add(Status::Fail, "checkpoint.signature", e.to_string());
            return report;
        }
    };
    if options.pinned_key.is_none() {
        report.add(Status::Note, "key.pinned", "key taken from the bundle: this shows that the bundle agrees with itself, not who signed it");
    }
    let checkpoint = match Checkpoint::open(&bundle.checkpoint, &key) {
        Ok(c) => c,
        Err(e) => {
            report.add(Status::Fail, "checkpoint.signature", e.to_string());
            return report;
        }
    };
    report.add(
        Status::Pass,
        "checkpoint.signature",
        format!("signed by {}, {} entries", key.name(), checkpoint.size),
    );
    report.size = checkpoint.size;
    report.root = B64.encode(checkpoint.root);

    check_witnesses(
        &bundle.checkpoint,
        options.witnesses,
        options.quorum,
        &mut report,
    );
    let histories = check_entries(bundle, &checkpoint, &mut report);
    check_seen(bundle, &key, &checkpoint, options, &mut report);
    check_histories(&histories, &mut report);
    check_keeping(bundle, &histories, &mut report);
    if bundle.scope == Scope::Log {
        check_access(&histories, &mut report);
    }
    check_scope(bundle, &checkpoint, &histories, &mut report);
    check_contents(bundle, &histories, contents, &mut report);
    check_recordings(bundle, &histories, contents, options, &mut report);
    check_heard(bundle, &histories, options.heard, &mut report);
    report
}

/// A file recorded with signatures must be, second for second, what the camera signed: the
/// service that received it cannot swap, drop or add footage and still pass.
fn check_recordings(
    bundle: &Bundle,
    histories: &Histories,
    contents: &BTreeMap<String, ContentDigest>,
    options: &Options,
    report: &mut Report,
) {
    for item in &bundle.items {
        let capture = capture_of(histories, &item.item);
        let Some(capture) = capture else {
            if !item.links.is_empty() {
                report.add(
                    Status::Fail,
                    "recording.chain",
                    format!(
                        "{} carries camera links the log knows nothing of",
                        item.item
                    ),
                );
            }
            continue;
        };
        let Some(camera) = CameraKey::parse(&capture.camera) else {
            report.add(
                Status::Fail,
                "recording.camera",
                "the log names a malformed camera key",
            );
            continue;
        };
        let kind = match camera {
            CameraKey::File(_) => "a key kept as a file",
            CameraKey::Tpm { .. } => "a key held in a TPM",
        };
        if options.cameras.is_empty() {
            report.add(
                Status::Note,
                "recording.camera",
                format!(
                    "signed by {}, {kind}, as the service recorded: give the camera's key to check it",
                    camera.name()
                ),
            );
        } else {
            report.check(
                options.cameras.iter().any(|k| k.trim() == capture.camera),
                "recording.camera",
                format!("signed by {}, {kind}, a camera you name", camera.name()),
                format!("signed by {}, which is none of your cameras", camera.name()),
            );
        }
        if let CameraKey::Tpm { .. } = &camera {
            check_chip(capture.tpm.as_deref(), &camera, options, report);
        }
        let mut chain = Chain::default();
        let mut hashes = Vec::new();
        let broken = item.links.iter().enumerate().find_map(|(second, note)| {
            match chain.push(note, &camera) {
                Ok(link) => {
                    hashes.push(link.sha256);
                    None
                }
                Err(why) => Some(format!("link {second} of {} {why}", item.item)),
            }
        });
        if let Some(why) = broken {
            report.add(Status::Fail, "recording.chain", why);
            continue;
        }
        if chain.head != capture.head
            || chain.seconds() != capture.seconds
            || chain.closed != capture.closed
        {
            report.add(
                Status::Fail,
                "recording.chain",
                format!(
                    "{} has {} signed seconds, not the {} the service received",
                    item.item,
                    chain.seconds(),
                    capture.seconds
                ),
            );
            continue;
        }
        report.add(
            Status::Pass,
            "recording.chain",
            format!("{} seconds, each signed and in order", chain.seconds()),
        );
        if let (CameraKey::Tpm { .. }, Some(first)) = (&camera, chain.first) {
            let before = capture.tpm.as_ref().map(|t| since(t.before, first));
            let (status, detail) = match (&chain.disagrees, before) {
                (Some(why), _) => (Status::Fail, why.clone()),
                (None, Some(Since::TurnedBack(why))) => (Status::Fail, why),
                _ if chain.unsafe_clock => (
                    Status::Note,
                    "the TPM had lost power without warning: its clock cannot vouch for the time"
                        .into(),
                ),
                (None, Some(Since::Kept)) => {
                    (Status::Pass, "the camera's clock kept with its TPM's".into())
                }
                _ => (
                    Status::Note,
                    "the TPM's clock is behind what was last seen of it: the time cannot be checked"
                        .into(),
                ),
            };
            report.add(status, "recording.clock", detail);
        }
        if !chain.closed {
            report.add(
                Status::Note,
                "recording.closed",
                format!(
                    "the camera never closed it: {} seconds are proven, what followed is unknown",
                    chain.seconds()
                ),
            );
        }
        if let Some(content) = contents.get(&item.item) {
            let same = content.size == chain.bytes
                && options.pieces.and_then(|p| p.get(&item.item)) == Some(&hashes);
            report.check(
                same,
                "recording.footage",
                "the file is, second for second, what the camera signed",
                "the file is not what the camera signed",
            );
        }
    }
}

fn capture_of<'a>(histories: &'a Histories, item: &str) -> Option<&'a Capture> {
    histories
        .get(item)?
        .iter()
        .find_map(|(e, _)| match &e.event {
            Event::Received { capture, .. } => capture.as_ref(),
            _ => None,
        })
}

/// A recording cut short before it reached the log looks like one the camera did not finish,
/// unless someone else holds a link from beyond the cut.
fn check_heard(bundle: &Bundle, histories: &Histories, heard: &[String], report: &mut Report) {
    let recorded: Vec<(&BundleItem, CameraKey)> = bundle
        .items
        .iter()
        .filter_map(|item| {
            let capture = capture_of(histories, &item.item)?;
            Some((item, CameraKey::parse(&capture.camera)?))
        })
        .collect();
    if heard.is_empty() {
        if !recorded.is_empty() {
            report.add(
                Status::Note,
                "recording.heard",
                "nothing the camera sent elsewhere is given: its newest seconds could be missing unseen",
            );
        }
        return;
    }
    for note in heard {
        let signed: Vec<_> = recorded
            .iter()
            .filter_map(|(item, camera)| Some((item, Link::open(note, camera)?.0)))
            .collect();
        let Some((_, link)) = signed.first() else {
            report.add(
                Status::Fail,
                "recording.heard",
                "a link that was heard is signed by no camera of this bundle",
            );
            continue;
        };
        let seconds = link.seq + u32::from(!link.last);
        let here = signed
            .iter()
            .find(|(item, _)| item.links.get(link.seq as usize) == Some(note));
        match here {
            Some((item, _)) => report.add(
                Status::Pass,
                "recording.heard",
                format!(
                    "{} has every second up to {seconds}, the newest that was heard",
                    item.item
                ),
            ),
            None => report.add(
                Status::Fail,
                "recording.heard",
                format!(
                    "the camera signed {seconds} seconds of recording {}, and this bundle does not have them as heard",
                    link.recording
                ),
            ),
        }
    }
}

/// What shows that a camera's key is in a TPM. The attestation key certified it, and the TPM's
/// maker certified the TPM; both can be checked again here. That the two keys are in that one
/// TPM was a conversation with the chip, so it takes someone's word: a witness's, if one of the
/// witnesses the reader names held that conversation itself.
fn check_chip(
    evidence: Option<&TpmEvidence>,
    camera: &CameraKey,
    options: &Options,
    report: &mut Report,
) {
    let certified = evidence.and_then(|e| {
        let CameraKey::Tpm { point, .. } = camera else {
            return None;
        };
        let [certificate, attestation, key, certify, signature] = [
            &e.ek_certificate,
            &e.attestation_key,
            &e.camera_key,
            &e.certify,
            &e.signature,
        ]
        .map(|field| B64.decode(field).ok());
        let (attestation, key, certify) = (attestation?, key?, certify?);
        let attester = tpm::Public::parse(&attestation)?;
        let held = tpm::Public::parse(&key)?;
        let statement = tpm::Attest::parse(&certify)?;
        let sound = attester.stays_in_its_tpm()
            && held.stays_in_its_tpm()
            && held.point == *point
            && statement.attested
                == tpm::Attested::Certify {
                    name: tpm::name(&key),
                }
            && tpm::signed(&attester.point, &certify, &signature?);
        sound.then_some((certificate?, &e.witnessed))
    });
    let Some((certificate, witnessed)) = certified else {
        report.add(
            Status::Fail,
            "recording.tpm",
            "nothing shows that the camera's key is in a TPM",
        );
        return;
    };
    let makers = options.tpm_makers;
    if !makers.is_empty() && !makers.iter().any(|ca| tpm::signed_by(&certificate, ca)) {
        report.add(
            Status::Fail,
            "recording.tpm",
            "the TPM's certificate is not signed by a maker you name",
        );
        return;
    }
    let witnesses: Vec<WitnessKey> = options
        .witnesses
        .iter()
        .filter_map(|k| WitnessKey::parse(k).ok())
        .collect();
    match enrol::vouched(witnessed, &witnesses, camera, &certificate) {
        Some(witness) => report.add(
            Status::Pass,
            "recording.tpm",
            format!("a key that cannot leave its TPM: {witness} tried the chip itself"),
        ),
        None => report.add(
            Status::Note,
            "recording.tpm",
            "certified as held in a TPM, but that the service tried the chip is its own word: no witness you name did",
        ),
    }
}

/// The size of each signed piece of each recording, as its links state it, unchecked.
pub fn piece_sizes(bundle: &Bundle) -> BTreeMap<String, Vec<u64>> {
    #[derive(Deserialize)]
    struct Size {
        size: u64,
    }
    let size = |note: &String| {
        let line = note.lines().nth(1)?;
        Some(serde_json::from_str::<Size>(line).ok()?.size)
    };
    bundle
        .items
        .iter()
        .filter(|i| !i.links.is_empty())
        .map(|i| {
            (
                i.item.clone(),
                i.links.iter().map(|n| size(n).unwrap_or(0)).collect(),
            )
        })
        .collect()
}

type Histories = BTreeMap<String, Vec<(Entry, Hash)>>;

fn check_entries(bundle: &Bundle, checkpoint: &Checkpoint, report: &mut Report) -> Histories {
    let mut histories = Histories::new();
    let mut previous = None;
    let mut bad = 0;
    for e in &bundle.entries {
        if previous.is_some_and(|p| e.index <= p) {
            report.add(
                Status::Fail,
                "entry.order",
                format!("entry {} is repeated or out of order", e.index),
            );
            bad += 1;
            continue;
        }
        previous = Some(e.index);
        let leaf = leaf_hash(e.data.as_bytes());
        if bundle.scope != Scope::Log {
            let included = decode_proof(&e.proof).is_some_and(|p| {
                verify_inclusion(&leaf, e.index, checkpoint.size, &p, &checkpoint.root)
            });
            if !included {
                report.add(
                    Status::Fail,
                    "entry.inclusion",
                    format!("entry {} is not the one in the signed tree", e.index),
                );
                bad += 1;
            }
        }
        match Entry::decode(&e.data) {
            Some(entry) if entry.seq == e.index => histories
                .entry(entry.subject())
                .or_default()
                .push((entry, leaf)),
            Some(entry) => {
                report.add(
                    Status::Fail,
                    "entry.index",
                    format!("entry {} says it is number {}", e.index, entry.seq),
                );
                bad += 1;
            }
            None => {
                report.add(
                    Status::Fail,
                    "entry.encoding",
                    format!("entry {} is not a well-formed entry", e.index),
                );
                bad += 1;
            }
        }
    }
    if bad == 0 && bundle.scope != Scope::Log {
        report.add(
            Status::Pass,
            "entry.inclusion",
            format!(
                "{} entries proven to be in the signed tree",
                bundle.entries.len()
            ),
        );
    }
    histories
}

fn check_seen(
    bundle: &Bundle,
    key: &VerifierKey,
    now: &Checkpoint,
    options: &Options,
    report: &mut Report,
) {
    let Some(note) = options.seen_checkpoint else {
        return;
    };
    let seen = match Checkpoint::open(note, key) {
        Ok(c) => c,
        Err(e) => {
            return report.add(
                Status::Fail,
                "seen.signature",
                format!("the earlier checkpoint: {e}"),
            )
        }
    };
    if seen.size > now.size {
        return report.add(
            Status::Fail,
            "seen.truncated",
            format!("you have seen {} entries, the bundle shows {}: entries were cut off or the bundle is old", seen.size, now.size),
        );
    }
    if seen.size == now.size {
        return report.check(
            seen.root == now.root,
            "seen.consistent",
            "same tree as the earlier checkpoint",
            "two different trees of the same size carry this key: the log was forked",
        );
    }
    // A full log can be recomputed; an export needs a proof from the service.
    let proof = if bundle.scope == Scope::Log {
        let tree =
            Tree::from_leaf_hashes(bundle.entries.iter().map(|e| leaf_hash(e.data.as_bytes())));
        (tree.len() == now.size).then(|| {
            tree.consistency_proof(seen.size, now.size)
                .unwrap_or_default()
        })
    } else {
        bundle
            .consistency
            .iter()
            .find(|c| c.old_size == seen.size)
            .and_then(|c| decode_proof(&c.proof))
    };
    match proof {
        None if seen.size > 0 => report.add(
            Status::Fail,
            "seen.consistent",
            format!(
                "no proof that this tree extends the {} entries you saw",
                seen.size
            ),
        ),
        proof => report.check(
            verify_consistency(
                seen.size,
                now.size,
                &proof.unwrap_or_default(),
                &seen.root,
                &now.root,
            ),
            "seen.consistent",
            format!("extends the earlier checkpoint of {} entries", seen.size),
            "this tree does not extend the earlier checkpoint: the past was rewritten",
        ),
    }
}

/// The log's own key can sign any history. A witness signs only a history that extends the
/// last one it saw, so asking for its signature shows that others were shown this log too.
fn check_witnesses(note: &str, witnesses: &[String], quorum: Option<usize>, report: &mut Report) {
    // With a quorum, one witness that did not sign is worth knowing but not a failure by itself.
    let missing = match quorum {
        Some(_) => Status::Note,
        None => Status::Fail,
    };
    // A witness named twice is one witness.
    let distinct: BTreeSet<&str> = witnesses.iter().map(|k| k.trim()).collect();
    let mut signed = 0;
    for key in &distinct {
        match WitnessKey::parse(key) {
            Err(e) => report.add(
                Status::Fail,
                "checkpoint.witnessed",
                format!("the witness key: {e}"),
            ),
            Ok(witness) => match witness.verify(note) {
                Ok(time) => {
                    signed += 1;
                    report.add(
                        Status::Pass,
                        "checkpoint.witnessed",
                        format!("cosigned by {} at Unix time {time}", witness.name()),
                    );
                }
                Err(_) => report.add(
                    missing,
                    "checkpoint.witnessed",
                    format!(
                        "no valid cosignature from {}: the witness has not seen this log",
                        witness.name()
                    ),
                ),
            },
        }
    }
    if let Some(needed) = quorum {
        let status = match needed > 0 && signed >= needed {
            true => Status::Pass,
            false => Status::Fail,
        };
        let of = distinct.len();
        report.add(
            status,
            "checkpoint.witnessed",
            format!("{signed} of {of} witnesses cosigned and {needed} are required"),
        );
    }
}

fn check_histories(histories: &Histories, report: &mut Report) {
    let mut broken = false;
    for (subject, entries) in histories {
        let mut prev: Option<String> = None;
        for (n, (entry, leaf)) in entries.iter().enumerate() {
            if entry.n != n as u64 || entry.prev != prev {
                report.add(
                    Status::Fail,
                    "history.chain",
                    format!("history of {subject} has a gap before entry {}", entry.seq),
                );
                broken = true;
                break;
            }
            prev = Some(hex::encode(leaf));
        }
        let deleted = entries
            .iter()
            .position(|(e, _)| matches!(e.event, Event::Deleted { .. }));
        if let Some(at) = deleted {
            let used_after = entries[at + 1..]
                .iter()
                .any(|(e, _)| matches!(e.event, Event::Received { .. } | Event::Derived { .. }));
            if used_after {
                report.add(
                    Status::Fail,
                    "history.deleted",
                    format!("{subject} was filled again after it was deleted"),
                );
                broken = true;
            }
        }
    }
    if !broken && !histories.is_empty() {
        report.add(
            Status::Pass,
            "history.chain",
            format!("{} histories without a gap", histories.len()),
        );
    }
}

/// No deletion under a hold or before the recorded retention ran out. Holds on a whole case
/// are entries of the case, so only a whole log shows them.
fn check_keeping(bundle: &Bundle, histories: &Histories, report: &mut Report) {
    fn held_at<'a>(entries: impl Iterator<Item = &'a (Entry, Hash)>, seq: u64) -> bool {
        entries
            .take_while(|(e, _)| e.seq < seq)
            .fold(false, |held, (e, _)| match e.event {
                Event::HoldSet { .. } => true,
                Event::HoldReleased { .. } => false,
                _ => held,
            })
    }
    let mut deletions = 0;
    let mut bad = false;
    for (subject, history) in histories {
        let Some((deletion, _)) = history
            .iter()
            .find(|(e, _)| matches!(e.event, Event::Deleted { .. }))
        else {
            continue;
        };
        deletions += 1;
        let case_held = bundle.scope == Scope::Log
            && histories
                .get(&format!("case:{}", deletion.case))
                .is_some_and(|c| held_at(c.iter(), deletion.seq));
        if case_held || held_at(history.iter(), deletion.seq) {
            report.add(
                Status::Fail,
                "history.hold",
                format!("{subject} was deleted while on legal hold"),
            );
            bad = true;
        }
        let until = history
            .iter()
            .take_while(|(e, _)| e.seq < deletion.seq)
            .fold(None, |until, (e, _)| match &e.event {
                Event::RetentionSet { until, .. } => Some(until.as_deref()),
                _ => until,
            });
        // Both are RFC 3339 in UTC with whole seconds, which sort as text.
        if until.is_some_and(|u| u.is_none_or(|u| u > deletion.time.as_str())) {
            report.add(
                Status::Fail,
                "history.retention",
                format!("{subject} was deleted before its retention ran out"),
            );
            bad = true;
        }
    }
    if deletions > 0 && !bad {
        report.add(
            Status::Pass,
            "history.retention",
            format!("{deletions} deletions, none under hold or before its time"),
        );
    }
}

/// Everyone who added, read or exported a file had been given access by an entry of the case.
/// An account slipped into the database leaves reads that no grant explains.
fn check_access(histories: &Histories, report: &mut Report) {
    let mut entries: Vec<&Entry> = histories.values().flatten().map(|(e, _)| e).collect();
    entries.sort_by_key(|e| e.seq);
    let mut members: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    let mut bad = false;
    for e in entries {
        let needs: &[&str] = match &e.event {
            Event::AccessGranted { user, role } => {
                members.insert((&e.case, user), role);
                continue;
            }
            Event::AccessRevoked { user } => {
                members.remove(&(e.case.as_str(), user.as_str()));
                continue;
            }
            Event::Received { .. } | Event::Derived { .. } | Event::RegionsSaved { .. } => {
                &["lead", "contributor"]
            }
            Event::Exported { .. } => &["lead"],
            Event::Viewed { what } if e.item.is_some() && what != "history" => {
                &["lead", "contributor", "viewer"]
            }
            _ => continue,
        };
        if !members
            .get(&(e.case.as_str(), e.actor.as_str()))
            .is_some_and(|role| needs.contains(role))
        {
            report.add(
                Status::Fail,
                "history.access",
                format!(
                    "entry {}: {} had no access to case {}",
                    e.seq, e.actor, e.case
                ),
            );
            bad = true;
        }
    }
    if !bad {
        report.add(
            Status::Pass,
            "history.access",
            "every file was handled by someone the log had let in",
        );
    }
}

fn check_scope(
    bundle: &Bundle,
    checkpoint: &Checkpoint,
    histories: &Histories,
    report: &mut Report,
) {
    match &bundle.scope {
        Scope::Log => {
            let tree =
                Tree::from_leaf_hashes(bundle.entries.iter().map(|e| leaf_hash(e.data.as_bytes())));
            report.check(
                tree.len() == checkpoint.size && tree.root() == checkpoint.root,
                "log.root",
                format!("all {} entries reproduce the signed root", tree.len()),
                format!(
                    "{} entries do not reproduce the signed root of {}",
                    tree.len(),
                    checkpoint.size
                ),
            );
        }
        Scope::Export { export_id } => {
            let mut all = !bundle.items.is_empty();
            for item in &bundle.items {
                let last = histories.get(&item.item).and_then(|h| h.last());
                let ends = matches!(last, Some((Entry { event: Event::Exported { export_id: id, .. }, .. }, _)) if id == export_id);
                if !ends {
                    all = false;
                    report.add(
                        Status::Fail,
                        "export.complete",
                        format!("history of {} does not end with this export", item.item),
                    );
                }
            }
            if all {
                report.add(
                    Status::Pass,
                    "export.complete",
                    "every history runs up to this export",
                );
            } else if bundle.items.is_empty() {
                report.add(Status::Fail, "export.complete", "an export without items");
            }
        }
    }
}

fn file_record(history: &[(Entry, Hash)]) -> Option<&FileRecord> {
    history.iter().find_map(|(e, _)| match &e.event {
        Event::Received { file, .. } | Event::Derived { file, .. } => Some(file),
        _ => None,
    })
}

/// The chunk size to use for each file of the bundle.
pub fn chunk_sizes(bundle: &Bundle) -> BTreeMap<String, u32> {
    let mut sizes = BTreeMap::new();
    for e in &bundle.entries {
        if let Some(Entry {
            item: Some(item),
            event: Event::Received { file, .. } | Event::Derived { file, .. },
            ..
        }) = Entry::decode(&e.data)
        {
            sizes.entry(item).or_insert(file.chunk_size);
        }
    }
    sizes
}

fn check_contents(
    bundle: &Bundle,
    histories: &Histories,
    contents: &BTreeMap<String, ContentDigest>,
    report: &mut Report,
) {
    for name in contents.keys() {
        if !bundle
            .items
            .iter()
            .any(|i| &i.item == name && i.path.is_some())
        {
            report.add(
                Status::Fail,
                "content.unlisted",
                format!("file {name} is in the bundle but no entry accounts for it"),
            );
        }
    }
    for item in &bundle.items {
        let id = &item.item;
        if !valid_id(id)
            || item
                .path
                .as_ref()
                .is_some_and(|p| *p != format!("content/{id}"))
        {
            report.add(
                Status::Fail,
                "content.path",
                format!("item {id:?} has an unsafe name or path"),
            );
            continue;
        }
        let Some(history) = histories.get(id) else {
            report.add(
                Status::Fail,
                "content.record",
                format!("no history for {id}"),
            );
            continue;
        };
        let Some(file) = file_record(history) else {
            report.add(
                Status::Fail,
                "content.record",
                format!("no entry records the file of {id}"),
            );
            continue;
        };
        check_source(id, history, histories, report);
        let deleted = history
            .iter()
            .any(|(e, _)| matches!(e.event, Event::Deleted { .. }));
        match (deleted, item.path.is_some(), contents.get(id)) {
            (true, false, None) => report.add(
                Status::Note,
                "content.deleted",
                format!("{id} was deleted: its history stays, its content is gone"),
            ),
            (true, _, _) => report.add(
                Status::Fail,
                "content.deleted",
                format!("{id} is recorded as deleted but the bundle holds a file"),
            ),
            (false, false, None) => report.add(
                Status::Note,
                "content.match",
                format!("{id}: file not part of the bundle, not checked"),
            ),
            (false, _, None) => report.add(
                Status::Fail,
                "content.match",
                format!("{id}: the file is missing"),
            ),
            (false, _, Some(d)) => report.check(
                d.size == file.size
                    && d.chunk_size == file.chunk_size
                    && hex::encode(d.root) == file.root,
                "content.match",
                format!("{id}: {} bytes, as recorded", d.size),
                format!(
                    "{id}: the file is not the recorded one ({} bytes, recorded {})",
                    d.size, file.size
                ),
            ),
        }
    }
}

fn check_source(id: &str, history: &[(Entry, Hash)], histories: &Histories, report: &mut Report) {
    let Some((source_item, source_root)) = history.iter().find_map(|(e, _)| match &e.event {
        Event::Derived {
            source_item,
            source_root,
            ..
        } => Some((source_item, source_root)),
        _ => None,
    }) else {
        return;
    };
    match histories.get(source_item).and_then(|h| file_record(h)) {
        Some(source) => report.check(
            &source.root == source_root,
            "derived.source",
            format!("{id} was made from {source_item}"),
            format!("{id} names a source file that {source_item} never held"),
        ),
        None => report.add(
            Status::Note,
            "derived.source",
            format!("{id} was made from {source_item}, which is not part of the bundle"),
        ),
    }
}
