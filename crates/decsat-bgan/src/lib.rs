// made by CasualArclamp
//! BGAN forward-link receiver: a Rust port of DecBGAN (Python, same author),
//! written against ETSI TS 102 744. See `docs/BGAN.md`.
pub mod bctpdu_per;
pub mod fec;
pub mod frame;
pub mod frontend;
pub mod f80t1q;
pub mod f80t1q_fec;
pub mod f80t1q_reasm;
pub mod session_narrow;
pub mod layers;
pub mod rx;
pub mod session;
pub mod spec;
pub mod tables;
pub mod turbo;
pub mod tx;

pub use rx::{MIN_DETECT_FRAMES, Sighting, detect_symbols};
