//! The parts of custody that decide whether evidence can be trusted. No I/O, no clock, no randomness.

pub mod bundle;
pub mod camera;
pub mod content;
pub mod entry;
pub mod merkle;
pub mod note;

pub use merkle::Hash;
