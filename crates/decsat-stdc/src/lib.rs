//! Inmarsat-C (STD-C) forward channels: the NCS common channel and the LES
//! TDMs, 1200 Bd BPSK in 8.64 s frames. See `docs/DESIGN.md` §3f.
//!
//! This crate has no DSP: it takes soft symbols from a demodulator and
//! gives back frames of 640 bytes ([`frame`]) and their packets
//! ([`packet`]). Messages and the content classifier will follow in their
//! own modules.
//!
//! The unique word and the scrambling table are those of SatDump's
//! `inmarsat_support/stdc` (GPL-3.0), whose unique word came from
//! Scytale-C. The frame layout was checked on recordings of LES 112
//! (2026-12-04): see the tests in `tests/recording.rs`.

pub mod frame;
pub mod packet;

pub use frame::{
    Deframer, FRAME_BYTES, FRAME_SYMBOLS, Frame, Miss, RowMatch, SYMBOL_RATE, find_rows,
};
pub use packet::{Check, Fields, Packet, Packets};
