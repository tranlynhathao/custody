//! The parts of custody that decide whether evidence can be trusted. No I/O, no clock, and no
//! randomness of its own.

pub mod bundle;
pub mod camera;
pub mod content;
pub mod enrol;
pub mod entry;
pub mod merkle;
pub mod note;
pub mod tpm;

pub use merkle::Hash;
