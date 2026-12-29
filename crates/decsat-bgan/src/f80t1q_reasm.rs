// made for the narrow Inmarsat forward bearer (F80T1Q4B)
//! Reassembly for the narrow bearer: turn the decoded block payloads into
//! CRC-validated Bearer Control PDUs, and read the BulletinBoard the broadcast
//! ones carry.
//!
//! The narrow F80T1Q carrier is a signalling channel: its blocks hold BCtPDUs
//! (TS 102 744-3-1 clause 5.1), broadcast PDUs (first octet `0xC9`) carrying
//! the BulletinBoard. Each PDU is protected by a CRC-16/X.25, so a surviving
//! PDU is proof the FEC decode was bit-exact. This reuses the wide-bearer
//! layers unchanged: [`crate::layers::bctpdu`] to find the PDUs by their CRC
//! and [`crate::layers::bulletin`] to read the BulletinBoard.

use crate::f80t1q_fec::BlockOut;
use crate::layers::bctpdu;
use crate::layers::bulletin::{self, BulletinBoard};

/// One CRC-valid PDU: its first (header) octet and its bytes including the CRC.
pub struct Pdu {
    pub header: u8,
    pub bytes: Vec<u8>,
}

pub struct Reasm {
    /// Every CRC-valid Bearer Control PDU, in stream order.
    pub pdus: Vec<Pdu>,
    /// How many are broadcast PDUs (0xC9, carrying a BulletinBoard).
    pub broadcast: usize,
    /// BulletinBoards parsed from the broadcast PDUs.
    pub bulletins: Vec<BulletinBoard>,
}

/// Reassemble the decoded blocks into CRC-valid BCtPDUs and parse the
/// BulletinBoards. Idle (all-zero) blocks contribute nothing; the CRC makes a
/// false PDU a ~1/65536 event, so a hit is real.
pub fn reassemble(blocks: &[BlockOut]) -> Reasm {
    let mut stream = Vec::new();
    for b in blocks {
        if b.decoded {
            stream.extend_from_slice(&b.payload);
        }
    }
    reassemble_stream(&stream)
}

/// As [`reassemble`], but over an already-concatenated payload byte stream
/// (used by the streaming session).
pub fn reassemble_stream(stream: &[u8]) -> Reasm {
    let mut pdus = Vec::new();
    let mut bulletins = Vec::new();
    let mut broadcast = 0;
    for (off, ln) in bctpdu::find_pdus_default(stream) {
        let bytes = stream[off..off + ln].to_vec();
        let header = bytes[0];
        if header == 0xC9 {
            broadcast += 1;
            if let Some(bb) = bulletin::parse(&bytes, bulletin::BCTPDU_HDR_BITS) {
                bulletins.push(bb);
            }
        }
        pdus.push(Pdu { header, bytes });
    }
    Reasm {
        pdus,
        broadcast,
        bulletins,
    }
}
