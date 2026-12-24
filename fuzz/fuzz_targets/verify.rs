//! Nothing a bundle contains may crash the verifier.
#![no_main]

use custody_core::bundle::{verify, Bundle, Options};
use custody_core::note::{Checkpoint, VerifierKey};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(bundle) = serde_json::from_slice::<Bundle>(data) {
        verify(&bundle, &Default::default(), &Options::default());
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = Checkpoint::parse(text);
        if let Ok(key) = VerifierKey::parse("PeterNeumann+c74f20a3+ARpc2QcUPDhMQegwxbzhKqiBfsVkmqq/LDE4izWy10TW") {
            let _ = key.open(text);
        }
    }
});
