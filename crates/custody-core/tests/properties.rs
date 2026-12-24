use custody_core::content::{root_of_chunks, ContentHasher};
use custody_core::merkle::{leaf_hash, verify_consistency, verify_inclusion, Tree};
use proptest::prelude::*;

fn tree(n: u64) -> Tree {
    Tree::from_leaf_hashes((0..n).map(|i| leaf_hash(&i.to_be_bytes())))
}

proptest! {
    #[test]
    fn inclusion_proofs_hold_and_only_for_their_leaf(n in 1u64..200, a: u64, b: u64) {
        let t = tree(n);
        let (i, j) = (a % n, b % n);
        let proof = t.inclusion_proof(i, n).unwrap();
        let root = t.root();
        prop_assert!(verify_inclusion(&t.leaf(i).unwrap(), i, n, &proof, &root));
        if i != j {
            prop_assert!(!verify_inclusion(&t.leaf(j).unwrap(), i, n, &proof, &root));
            prop_assert!(!verify_inclusion(&t.leaf(i).unwrap(), j, n, &proof, &root));
        }
    }

    #[test]
    fn consistency_proofs_hold_and_catch_a_rewritten_past(n in 1u64..200, a: u64, b: u64) {
        let t = tree(n);
        let old = 1 + a % n;
        let proof = t.consistency_proof(old, n).unwrap();
        let old_root = t.root_at(old).unwrap();
        prop_assert!(verify_consistency(old, n, &proof, &old_root, &t.root()));
        let changed = b % old;
        let forged = Tree::from_leaf_hashes((0..n).map(|i| {
            leaf_hash(&(if i == changed { u64::MAX } else { i }).to_be_bytes())
        }));
        let forged_proof = forged.consistency_proof(old, n).unwrap();
        prop_assert!(!verify_consistency(old, n, &forged_proof, &old_root, &forged.root()));
    }

    #[test]
    fn streaming_hash_does_not_depend_on_the_pieces(data in prop::collection::vec(any::<u8>(), 0..3000), chunk in 1u32..300, piece in 1usize..500) {
        let mut h = ContentHasher::new(chunk).unwrap();
        data.chunks(piece).for_each(|p| h.update(p));
        let d = h.finish();
        prop_assert_eq!(d.size, data.len() as u64);
        prop_assert_eq!(d.root, root_of_chunks(&data, chunk as usize));
    }
}
